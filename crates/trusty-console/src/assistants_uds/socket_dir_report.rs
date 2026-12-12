//! The startup report on the ask-socket directory (#13414).
//!
//! Why: a console whose `TRUSTY_DATA_DIR_OVERRIDE` points away from the ask
//! daemons' directory answers every ask 503 while `/health` stays 200, and
//! nothing at startup said where it looked (#13402).
//! What: [`report_socket_dir`] counts the ask sockets in one directory and
//! builds the warning; [`log_startup_report`] resolves the directory once at
//! startup and logs the report through `tracing`. Neither creates the directory.
//! Test: `sockets_present_give_the_info_line_only`,
//! `an_empty_dir_warns_and_names_it`, `a_missing_dir_warns_and_is_not_created`,
//! `an_override_is_named_in_the_warning`.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{InstanceId, socket_path_in};
use crate::server::AppState;

/// The two halves of `socket_path_in`'s file name around the instance id.
const SOCKET_PREFIX: &str = "trusty-agents-";
const SOCKET_SUFFIX: &str = ".sock";

/// What the console found in its ask-socket directory at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SocketDirReport {
    /// The resolved ask-socket directory.
    pub(crate) dir: PathBuf,
    /// How many `trusty-agents-<id>.sock` entries it holds.
    pub(crate) sockets: usize,
    /// The WARN line, when the directory is missing, unreadable or empty.
    pub(crate) warning: Option<String>,
}

impl SocketDirReport {
    /// The INFO line naming the directory and the socket count.
    pub(crate) fn info_line(&self) -> String {
        format!(
            "assistants: ask-socket directory {}; {} ask socket(s) present",
            self.dir.display(),
            self.sockets
        )
    }

    /// Log the INFO line, then the WARN line when there is one.
    pub(crate) fn emit(&self) {
        tracing::info!("{}", self.info_line());
        if let Some(warning) = &self.warning {
            tracing::warn!("{warning}");
        }
    }
}

/// Count the ask sockets in `dir` and build the startup report.
///
/// Why: the pure half of the #13414 report, so tests need no environment.
/// What: reads `dir` without creating it. A missing, unreadable or socketless
/// directory yields a warning naming `dir`, plus `TRUSTY_DATA_DIR_OVERRIDE`
/// and its value when `override_value` is non-blank. A `*.sock.lock` file is
/// not a socket. Never panics.
/// Test: `sockets_present_give_the_info_line_only`,
/// `an_empty_dir_warns_and_names_it`, `a_missing_dir_warns_and_is_not_created`,
/// `an_override_is_named_in_the_warning`.
pub(crate) fn report_socket_dir(dir: &Path, override_value: Option<&str>) -> SocketDirReport {
    let state = match count_sockets(dir) {
        Ok(sockets) if sockets > 0 => {
            return SocketDirReport {
                dir: dir.to_path_buf(),
                sockets,
                warning: None,
            };
        }
        Ok(_) => "holds no trusty-agents-*.sock file".to_owned(),
        Err(why) => why,
    };
    let override_note = match override_value.filter(|v| !v.trim().is_empty()) {
        Some(value) => format!(
            "; {}={value} is set, so the ask daemons must run with the same value",
            trusty_common::DATA_DIR_OVERRIDE_ENV
        ),
        None => String::new(),
    };
    SocketDirReport {
        dir: dir.to_path_buf(),
        sockets: 0,
        warning: Some(format!(
            "assistants: ask-socket directory {} {state}; every ask will answer 503 \
             \"assistant not running\" until an ask daemon listens there{override_note}",
            dir.display()
        )),
    }
}

/// Resolve the ask-socket directory as the ask route does and log the report.
///
/// Why: #13414 — the one startup call site; the ask route resolves the same
/// directory per request through `AppState::assistants_data_dir`.
/// What: an unresolvable directory is a WARN, never an error; startup goes on.
/// Test: none direct; the report it logs is covered by the module tests.
pub(crate) fn log_startup_report(state: &AppState) {
    let override_value = std::env::var(trusty_common::DATA_DIR_OVERRIDE_ENV).ok();
    match state.assistants_data_dir() {
        Ok(dir) => report_socket_dir(&dir, override_value.as_deref()).emit(),
        Err(e) => tracing::warn!(
            "assistants: ask-socket directory did not resolve ({e:#}); every ask will answer 503"
        ),
    }
}

/// The number of ask sockets in `dir`, or why `dir` could not be read.
fn count_sockets(dir: &Path) -> Result<usize, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err("does not exist".to_owned()),
        Err(e) => return Err(format!("could not be read ({e})")),
    };
    Ok(entries
        .filter_map(Result::ok)
        .filter(|entry| is_ask_socket(dir, &entry.file_name()))
        .count())
}

/// Whether `name` is exactly the file name `socket_path_in` gives some instance.
fn is_ask_socket(dir: &Path, name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    let Some(raw_id) = name
        .strip_prefix(SOCKET_PREFIX)
        .and_then(|rest| rest.strip_suffix(SOCKET_SUFFIX))
    else {
        return false;
    };
    // #13414: round-trip through `socket_path_in` so the count follows its spelling.
    InstanceId::parse(raw_id).is_ok_and(|id| socket_path_in(dir, &id) == dir.join(name))
}
