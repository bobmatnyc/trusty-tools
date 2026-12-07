//! The relay check's mode: `[pm] task_ref_mode` in tm's `config.toml`
//! (#12897).
//!
//! Why: the owner ruled one setting for every task-reference check, so the
//! Architect relay path reads the key tm's daemon and PM guard read, and
//! nothing else. `TASK_TAG_MODE` and `<checkout>/local/task-mode` are removed:
//! each still present is named in one stderr line and ignored.
//! What: [`read_mode`] resolves `<config dir>/.trusty-mpm/config.toml` with the
//! crate's install-path resolver and reads it with [`mode_of_file`]. The crate
//! has no TOML reader (leaf rule #9171 A1), so [`mode_in`] scans for the one
//! key, and it is the ONE reader: tm's daemon and PM hook call
//! [`mode_of_file`] too, and the Python twin `task_tag.mode_in` follows the
//! same rules, so one file gives one mode everywhere. An absent file or key is
//! the compiled default, `warn`. An unreadable file, an unresolvable config
//! dir or a malformed setting is also `warn`, and the fault is named.
//! Test: `mode_in_reads_the_pm_key_only`, `mode_in_refuses_a_malformed_value`,
//! `read_mode_agrees_with_the_daemon_on_every_form`,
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

/// `[pm] task_ref_mode` in `text`: `Ok(Some(mode))`, `Ok(None)` when nothing
/// sets the key, or `Err(reason)` for a setting the scan cannot trust.
///
/// Why: the leaf rule keeps a TOML parser out of the crate; one key needs none,
/// and every surface calls this one scan (#12897).
/// What: `#` and blank lines are skipped. A `[a.b]` header opens that table
/// (`[[name]]` opens none); a key line `k.j = v` names `<table>.k.j`. The key
/// is `pm.task_ref_mode` reached by a `[pm]` table, a dotted key, or a
/// `pm = { ... }` inline table. Its value is one basic or literal string,
/// `warn` or `refuse`, then nothing or a `#` comment. `Err` for a bad value,
/// the key set twice, `pm` defined twice, or a header with no closing `]`
/// (the key's table is then unknown). Other TOML syntax is not checked.
/// Test: `mode_in_reads_the_pm_key_only`, `mode_in_refuses_a_malformed_value`,
/// `read_mode_agrees_with_the_daemon_on_every_form`.
pub fn mode_in(text: &str) -> Result<Option<&'static str>, String> {
    let mut table: Option<Vec<String>> = Some(Vec::new());
    let (mut pm_defined, mut found) = (false, None);
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("[[") {
            table = None;
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            let Some((name, _)) = header.split_once(']') else {
                return Err(format!("the table header {line} has no closing ]"));
            };
            let path = key_path(name);
            if path == ["pm"] {
                define_pm(&mut pm_defined)?;
            }
            table = Some(path);
            continue;
        }
        let (Some(prefix), Some((key, value))) = (table.as_ref(), line.split_once('=')) else {
            continue;
        };
        let mut path = prefix.clone();
        path.extend(key_path(key));
        let value = value.trim();
        if path == ["pm", "task_ref_mode"] {
            set_once(&mut found, word(value)?)?;
        } else if path == ["pm"] && value.starts_with('{') {
            define_pm(&mut pm_defined)?;
            if let Some(inner) = inline_value(value) {
                set_once(&mut found, word(inner)?)?;
            }
        }
    }
    Ok(found)
}

/// A dotted key's parts, each trimmed and with one pair of quotes removed.
fn key_path(key: &str) -> Vec<String> {
    key.split('.')
        .map(|part| {
            let part = part.trim();
            let unquote = |q: char| part.strip_prefix(q).and_then(|p| p.strip_suffix(q));
            unquote('"')
                .or_else(|| unquote('\''))
                .unwrap_or(part)
                .to_owned()
        })
        .collect()
}

/// The `task_ref_mode` value inside a `{ ... }` inline table, if it has one.
fn inline_value(value: &str) -> Option<&str> {
    let body = value.strip_prefix('{')?;
    let body = body.rfind('}').map_or(body, |end| &body[..end]);
    body.split(',').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key_path(key) == ["task_ref_mode"]).then_some(value.trim())
    })
}

/// #12897: a second `[pm]` table (or inline table) is a fault, never "first wins".
fn define_pm(defined: &mut bool) -> Result<(), String> {
    if std::mem::replace(defined, true) {
        return Err("the [pm] table is defined more than once".to_owned());
    }
    Ok(())
}

/// #12897: a second value for the key is a fault, never "first wins".
fn set_once(found: &mut Option<&'static str>, mode: &'static str) -> Result<(), String> {
    if found.replace(mode).is_some() {
        return Err(format!("{SETTING} is set more than once"));
    }
    Ok(())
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
    let mode = match crate::bootstrap::grant_config(env).map(|path| mode_of_file(&path)) {
        None | Some(Err(ModeFault::Unreadable(_))) => {
            notes.push(unread);
            DEFAULT_MODE
        }
        Some(Err(ModeFault::Malformed(e))) => {
            notes.push(format!("task_tag: {e}; using the default ({DEFAULT_MODE})"));
            DEFAULT_MODE
        }
        Some(Ok(m)) => m.unwrap_or(DEFAULT_MODE),
    };
    ModeRead { mode, notes }
}

/// Why a config file's setting could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeFault {
    /// The file exists but could not be read; the I/O error.
    Unreadable(String),
    /// The file was read and [`mode_in`] refused it; the reason.
    Malformed(String),
}

/// The setting in the config file at `path`: `Ok(None)` for an absent file or
/// key, else as [`mode_in`].
///
/// Why: tm's daemon, its PM hook and this crate's relay check read the file
/// through this one function, so they cannot disagree (#12897).
/// Test: `read_mode_agrees_with_the_daemon_on_every_form` here;
/// `resolve_mode_agrees_with_the_relay_path_on_every_form` in trusty-mpm.
pub fn mode_of_file(path: &Path) -> Result<Option<&'static str>, ModeFault> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => {
            tracing::debug!(path = %path.display(), error = %e, "task-ref config unreadable");
            Err(ModeFault::Unreadable(e.to_string()))
        }
        Ok(text) => mode_in(&text).map_err(ModeFault::Malformed),
    }
}
