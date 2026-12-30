//! The one-time removal of the `statusLine` earlier tm releases wrote into a
//! project's settings files and into `~/.claude/settings.json` (#12077).
//!
//! Why: up to 1.14.16 every launch and resume wrote `statusLine` =
//! `<tm> statusline` into `<ws>/.claude/settings.json`, and the user tier got
//! the same entry (1.14.14 `statusline.rs`). tm now carries its `statusLine` on
//! the launch's `--settings` body (`launch_policy::carrier_hooks`), so those
//! entries are tm's to take back, once, and an operator's `statusLine` stays.
//! What: [`is_tm_statusline_entry`] is the identity rule.
//! [`clean_tm_project_statusline`] runs [`strip_tm_statusline`] over both
//! project files as a step of the launch-key pass, whose marker records it.
//! [`clean_tm_home_statusline_once`] runs it over each user-tier file the
//! retired writer could have written ([`user_statusline_files`]:
//! `<home>/.claude/settings.json`, and the relocated
//! `<CLAUDE_CONFIG_DIR>/settings.json` unless it is tm's managed `claude-config`), once per file,
//! recorded under `files` in the home's launch-key marker in tm's state dir
//! (`<home>/.trusty-tools/trusty-mpm/`). A rewrite keeps every other byte
//! (`crate::core::settings_text_edit`); a failure writes no marker.
//! Test: `claude_settings_keys_cleanup_tests.rs` (project tier),
//! `claude_sandbox_cleanup_user_tests.rs` (user tier).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::LAUNCH_KEYS_CLEANUP_MARKER_FILE;
use super::cleanup::{SandboxCleanupError, marker_body, write_marker};
use super::detect::{read_object, read_text_object};
use crate::core::session_launch::launch_hooks::PROJECT_SETTINGS_FILES;

/// The Claude Code status-bar key.
pub const STATUSLINE_KEY: &str = "statusLine";

/// Whether `entry` (a `statusLine` value) is one a tm binary wrote.
///
/// What: an object whose `command` is a tm binary's `statusline` invocation
/// ([`crate::core::standalone::hooks::is_mpm_statusline_command`]).
/// Test: `tms_statusline_is_removed_from_both_project_files_12077`,
/// `an_operator_statusline_is_never_touched_in_the_project_12077`.
pub fn is_tm_statusline_entry(entry: &Value) -> bool {
    entry
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(crate::core::standalone::hooks::is_mpm_statusline_command)
}

/// What [`strip_tm_statusline`] found in one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Strip {
    /// No file, no `statusLine`, or a symlink (never replaced); nothing written.
    Nothing,
    /// The operator's `statusLine`; nothing written.
    Kept,
    /// tm's `statusLine`, removed.
    Removed,
}

/// Remove tm's `statusLine` from `file`, keeping every other byte.
///
/// What: under the settings lock, re-read; remove the member only when
/// [`is_tm_statusline_entry`] claims it, and publish the edited text.
///
/// # Errors
///
/// [`SandboxCleanupError::Read`] for a file that exists and is not a JSON
/// object; [`SandboxCleanupError::Write`] for a lock, edit or publish failure.
fn strip_tm_statusline(file: &Path) -> Result<Strip, SandboxCleanupError> {
    let write = |source| SandboxCleanupError::Write {
        path: file.to_path_buf(),
        source,
    };
    // No lock sidecar for a missing file; `publish` would replace a link.
    match std::fs::symlink_metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Strip::Nothing),
        Err(e) => return Err(write(e)),
        Ok(meta) if meta.file_type().is_symlink() => {
            tracing::warn!(path = %file.display(), "#12077: a symlinked settings file keeps its statusLine");
            return Ok(Strip::Nothing);
        }
        Ok(_) => {}
    }
    crate::core::settings_lock::with_settings_lock(file, || {
        let Some((text, mut value)) = read_text_object(file)? else {
            return Ok(Strip::Nothing);
        };
        let Some(map) = value.as_object_mut() else {
            return Ok(Strip::Nothing);
        };
        match map.get(STATUSLINE_KEY) {
            None => return Ok(Strip::Nothing),
            Some(entry) if !is_tm_statusline_entry(entry) => return Ok(Strip::Kept),
            Some(_) => {}
        }
        map.remove(STATUSLINE_KEY);
        let edited = crate::core::settings_text_edit::rewrite_to(&text, &value)
            .map_err(|why| write(std::io::Error::other(why)))?;
        // #8545: never the operator's real home from a test.
        crate::core::home_write_fence::check(file);
        crate::core::settings_lock::publish_bytes(file, edited.as_bytes()).map_err(write)?;
        Ok(Strip::Removed)
    })
    .map_err(write)?
}

/// The project tier's `statusLine` step of the launch-key pass (#12077).
///
/// What: [`strip_tm_statusline`] over `<ws>/.claude/settings.json` and
/// `settings.local.json`; returns the labels removed and kept
/// (`statusLine`, `settings.local.json/statusLine`). Removals log at info.
///
/// # Errors
///
/// The first file's [`SandboxCleanupError`]; the caller writes no marker.
pub(super) fn clean_tm_project_statusline(
    workspace: &Path,
) -> Result<(Vec<String>, Vec<String>), SandboxCleanupError> {
    let (mut removed, mut kept) = (Vec::new(), Vec::new());
    for name in PROJECT_SETTINGS_FILES {
        let file = workspace.join(".claude").join(name);
        let label = match name {
            "settings.json" => STATUSLINE_KEY.to_owned(),
            other => format!("{other}/{STATUSLINE_KEY}"),
        };
        match strip_tm_statusline(&file)? {
            Strip::Removed => {
                tracing::info!(path = %file.display(), "#12077: removed the statusLine an earlier tm wrote");
                removed.push(label);
            }
            Strip::Kept => kept.push(label),
            Strip::Nothing => {}
        }
    }
    Ok((removed, kept))
}

/// The marker field that records the project step (#12077).
pub(super) fn project_step(removed: &[String], kept: &[String]) -> Value {
    json!({"removed": removed, "kept": kept})
}

/// What one user-tier `statusLine` run did, for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeStatuslineOutcome {
    /// The marker already records this file; nothing was read or written.
    AlreadyDone,
    /// The settings file is a symlink; nothing written, not recorded.
    SymlinkedSettings(PathBuf),
    /// The file was read (or is absent) and recorded in the marker.
    Done {
        /// `true` when tm's `statusLine` was removed.
        removed: bool,
        /// `true` when an operator `statusLine` was kept.
        kept: bool,
    },
}

/// The user tier's marker: tm's launch-key marker under
/// `<config base of home>/.trusty-tools/trusty-mpm/`, one per home, recording
/// each user-tier file it finished under `files`.
fn home_marker(home: &Path) -> Result<PathBuf, SandboxCleanupError> {
    let base = crate::core::config_base::try_config_base_under(home).map_err(|e| {
        SandboxCleanupError::Marker {
            path: home.to_path_buf(),
            source: std::io::Error::other(e.to_string()),
        }
    })?;
    Ok(base
        .join(trusty_common::crate_config::TRUSTY_TOOLS_DIR)
        .join(crate::core::trusty_tools_config::CRATE_NAME)
        .join(LAUNCH_KEYS_CLEANUP_MARKER_FILE))
}

/// Whether `dir` is tm's managed `claude-config`, whose seeded `statusLine` is
/// intended and stays (#12077).
fn is_managed_config_dir(home: &Path, dir: &Path) -> bool {
    let same = |a: &Path, b: &Path| {
        a == b
            || matches!(
                (std::fs::canonicalize(a), std::fs::canonicalize(b)),
                (Ok(x), Ok(y)) if x == y
            )
    };
    let under_home = crate::core::trusty_tools_config::managed_claude_config_dir_at(home);
    same(dir, &under_home)
        || crate::core::trusty_tools_config::managed_claude_config_dir()
            .is_some_and(|managed| same(dir, &managed))
}

/// The user-tier settings files the retired statusLine writer could have
/// written for this launch (#12077, #9846, #9999).
///
/// What: `<home>/.claude/settings.json`, and `<config_dir>/settings.json` when
/// the launch names a config dir (the relocated `CLAUDE_CONFIG_DIR`), each
/// through [`crate::core::session_launch::user_settings_for_write`], the
/// writer's own resolution. tm's managed `claude-config` is left out.
/// Test: `a_relocated_user_tier_statusline_is_removed_once_12077`.
pub fn user_statusline_files(home: &Path, config_dir: Option<&Path>) -> Vec<PathBuf> {
    use crate::core::session_launch::user_settings_for_write;
    let mut files: Vec<PathBuf> = user_settings_for_write(Some(home), None)
        .into_iter()
        .collect();
    if let Some(dir) = config_dir.filter(|dir| !is_managed_config_dir(home, dir))
        && let Some(file) = user_settings_for_write(Some(home), Some(dir))
        && !files.contains(&file)
    {
        files.push(file);
    }
    files
}

/// Remove tm's `statusLine` from the user-tier `file`, once per home.
///
/// Why: see the module doc. One marker per home, not per workspace, so a tm
/// `statusLine` the operator puts back after the pass stays.
/// What: the home's marker already lists `file` →
/// [`HomeStatuslineOutcome::AlreadyDone`]; a symlinked file →
/// [`HomeStatuslineOutcome::SymlinkedSettings`], not recorded; otherwise
/// [`strip_tm_statusline`], then `file` is added to the marker's `files` with
/// what was removed and kept. An absent file is not created.
///
/// # Errors
///
/// A read, lock, publish or marker failure; `file` is then not recorded, so
/// the next launch retries it.
///
/// Test: `tms_user_tier_statusline_is_removed_once_12077`,
/// `an_operator_user_tier_statusline_is_never_touched_12077`,
/// `a_user_tier_statusline_write_failure_retries_next_launch_12077`,
/// `a_relocated_user_tier_statusline_is_removed_once_12077`.
pub fn clean_tm_home_statusline_once(
    home: &Path,
    file: &Path,
) -> Result<HomeStatuslineOutcome, SandboxCleanupError> {
    let marker = home_marker(home)?;
    let key = file.display().to_string();
    let mut body =
        read_object(&marker)?.unwrap_or_else(|| marker_body("user-statusline", &[], false));
    if body.get("files").and_then(|f| f.get(&key)).is_some() {
        return Ok(HomeStatuslineOutcome::AlreadyDone);
    }
    if std::fs::symlink_metadata(file).is_ok_and(|m| m.file_type().is_symlink()) {
        return Ok(HomeStatuslineOutcome::SymlinkedSettings(file.to_path_buf()));
    }
    let strip = strip_tm_statusline(file)?;
    let (removed, kept) = (strip == Strip::Removed, strip == Strip::Kept);
    if !body.get("files").is_some_and(Value::is_object) {
        body["files"] = json!({});
    }
    body["files"][key] = json!({"removed": removed, "kept": kept});
    crate::core::home_write_fence::check(&marker);
    write_marker(&marker, &body)?;
    Ok(HomeStatuslineOutcome::Done { removed, kept })
}

/// The user-tier `statusLine` run of a launch: never refuses it (#12077).
///
/// What: [`clean_tm_home_statusline_once`] for each of
/// [`user_statusline_files`]; a removal logs at info, a kept operator value, a
/// symlink skip and a failure (naming the file) at warn.
///
/// #13351: a file `scope` does not admit is skipped, logged at error.
pub(super) fn clean_tm_home_statusline_on_launch(
    home: &Path,
    config_dir: Option<&Path>,
    scope: &crate::core::launch_home::SandboxScope,
) {
    // #8545: a test that reached a launch without pinning its home skips the
    // operator's real files and marker; the fence is never armed in production.
    let marker_fenced =
        home_marker(home).is_ok_and(|marker| crate::core::home_write_fence::is_fenced(&marker));
    // #13351: the marker is a write too; outside the sandbox, the step is skipped.
    if home_marker(home).is_ok_and(|marker| !super::cleanup::admitted(scope, &marker)) {
        return;
    }
    for file in user_statusline_files(home, config_dir) {
        if marker_fenced || crate::core::home_write_fence::is_fenced(&file) {
            tracing::debug!(path = %file.display(), "#12077: fenced test home; statusLine cleanup skipped");
            continue;
        }
        // #13351: a sandboxed launch never rewrites a live user tier.
        if !super::cleanup::admitted(scope, &file) {
            continue;
        }
        match clean_tm_home_statusline_once(home, &file) {
            Ok(HomeStatuslineOutcome::Done { removed, kept }) => {
                if removed {
                    tracing::info!(path = %file.display(), "#12077: removed the statusLine tm wrote into the user settings");
                }
                if kept {
                    tracing::warn!(path = %file.display(), "#12077: kept the user settings statusLine because it is not tm's");
                }
            }
            Ok(HomeStatuslineOutcome::SymlinkedSettings(path)) => tracing::warn!(
                path = %path.display(),
                "#12077: the user settings file is a symlink; its statusLine cleanup is skipped"
            ),
            Ok(HomeStatuslineOutcome::AlreadyDone) => {}
            Err(err) => tracing::warn!(
                path = %file.display(),
                error = %err,
                "#12077: user settings statusLine cleanup failed; the launch goes ahead and a later launch retries"
            ),
        }
    }
}
