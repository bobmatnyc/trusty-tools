//! The relay check's mode: `[pm] task_ref_mode` in tm's `config.toml`
//! (#12897).
//!
//! Why: the owner ruled one setting for every task-reference check, so the
//! Architect relay path reads the key tm's daemon and PM guard read, and
//! nothing else. `TASK_TAG_MODE` and `<checkout>/local/task-mode` are removed:
//! each still present is named in one stderr line and ignored.
//! What: [`read_mode`] resolves `<config dir>/.trusty-mpm/config.toml` with the
//! crate's install-path resolver and scans it with [`mode_in`]. The crate has
//! no TOML reader (leaf rule #9171 A1), so [`mode_in`] reads the one key by
//! line: the first `task_ref_mode = "<word>"` (or `'<word>'`) inside a `[pm]`
//! table, with an optional trailing `#` comment. An absent file or key is the
//! compiled default, `warn`. An unreadable file, an unresolvable config dir or
//! a malformed value is also `warn`, with one stderr line. The Python twin,
//! `task_tag.mode`, reads the file with the same rules.
//! Test: `mode_in_reads_the_pm_key_only`, `mode_in_refuses_a_malformed_value`,
//! `read_mode_names_each_removed_setting` (`tests/tasks_w3d2_tag.rs`).

use std::path::Path;

use crate::architect_config::Env;

/// The setting the line names, as the operator writes it.
pub const SETTING: &str = "[pm] task_ref_mode";

/// The compiled default (`TaskRefMode::default()` in trusty-mpm).
pub const DEFAULT_MODE: &str = "warn";

/// The two values the key takes.
const MODES: [&str; 2] = ["warn", "refuse"];

/// The resolved mode and the stderr lines the resolution owes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeRead {
    /// `warn` or `refuse`.
    pub mode: &'static str,
    /// One line per removed setting present, then one for a config that
    /// could not be used; each without its newline.
    pub notes: Vec<String>,
}

/// The removed-setting line for `name`.
fn removed(name: &str) -> String {
    format!("task_tag: {name} is removed and ignored; set {SETTING} in tm's config.toml")
}

/// `[pm] task_ref_mode` in `text`: `Ok(Some(mode))`, `Ok(None)` when no `[pm]`
/// table holds the key, or `Err(reason)` for a value that is not `"warn"` or
/// `"refuse"`.
///
/// Why: the leaf rule keeps a TOML parser out of the crate; one key needs none.
/// What: a line scan. `#` lines and blank lines are skipped; a `[name]` line
/// opens table `name` (`[[name]]` opens none); in `[pm]`, the first
/// `task_ref_mode = <value>` line decides. The value is one basic or literal
/// string, then nothing or a `#` comment.
/// Test: `mode_in_reads_the_pm_key_only`, `mode_in_refuses_a_malformed_value`.
pub fn mode_in(text: &str) -> Result<Option<&'static str>, String> {
    let mut in_pm = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_pm = !line.starts_with("[[")
                && line[1..]
                    .split_once(']')
                    .is_some_and(|(name, _)| name.trim() == "pm");
            continue;
        }
        if !in_pm {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "task_ref_mode" {
            continue;
        }
        return word(value.trim()).map(Some);
    }
    Ok(None)
}

/// One quoted `warn` or `refuse`, then nothing or a `#` comment.
fn word(value: &str) -> Result<&'static str, String> {
    let bad = || Err(format!("{SETTING} is {value}, not \"warn\" or \"refuse\""));
    let Some(quote) = value.chars().next().filter(|c| *c == '"' || *c == '\'') else {
        return bad();
    };
    let Some((inner, rest)) = value[1..].split_once(quote) else {
        return bad();
    };
    let rest = rest.trim();
    if !(rest.is_empty() || rest.starts_with('#')) {
        return bad();
    }
    match MODES.into_iter().find(|m| *m == inner) {
        Some(m) => Ok(m),
        None => bad(),
    }
}

/// Why: the relay check's one mode source (see the module doc).
/// What: the removed-setting lines first (`TASK_TAG_MODE` set to anything
/// non-empty, then an existing `<checkout>/local/task-mode`), then the mode
/// from the config file: absent file or key gives [`DEFAULT_MODE`] silently;
/// an unresolvable config dir, an unreadable file or a malformed value gives
/// [`DEFAULT_MODE`] and one line.
/// Test: `read_mode_names_each_removed_setting`,
/// `read_mode_falls_back_on_a_broken_config`.
pub fn read_mode(env: Env<'_>, checkout: &Path) -> ModeRead {
    let mut notes = Vec::new();
    if env("TASK_TAG_MODE").is_some_and(|v| !v.is_empty()) {
        notes.push(removed("TASK_TAG_MODE"));
    }
    if checkout.join("local").join("task-mode").exists() {
        notes.push(removed("local/task-mode"));
    }
    let unread = format!(
        "task_tag: tm's config.toml could not be read; {SETTING} uses the default ({DEFAULT_MODE})"
    );
    let mode = match crate::bootstrap::grant_config(env) {
        None => {
            notes.push(unread);
            DEFAULT_MODE
        }
        Some(path) => match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => DEFAULT_MODE,
            Err(e) => {
                tracing::debug!(
                    path = %path.display(),
                    error = %e,
                    "task-ref config unreadable"
                );
                notes.push(unread);
                DEFAULT_MODE
            }
            Ok(text) => match mode_in(&text) {
                Ok(m) => m.unwrap_or(DEFAULT_MODE),
                Err(e) => {
                    notes.push(format!("task_tag: {e}; using the default ({DEFAULT_MODE})"));
                    DEFAULT_MODE
                }
            },
        },
    };
    ModeRead { mode, notes }
}
