//! The port of the Architect's `statusline-tee.sh` (#12030 P3a; frozen at
//! architect `2088d57a4b`).
//!
//! Why: Claude Code passes `rate_limits` in the statusLine stdin JSON, and
//! the Architect reads the figures from a cache instead of typing `/usage`.
//! The status line must never break, so every cache failure is silent.
//! What: [`run`] reads stdin once ([`payload_of`]: NUL bytes dropped, every
//! trailing newline stripped, as `$(cat)` does), writes the cache when the
//! payload holds the literal `"rate_limits"` ([`cache_step`], fail-open),
//! then runs `tm statusline ARGS...` with the payload on stdin and returns
//! its exit status ([`run_tm`]). Paths come from [`Paths::resolve`].
//! Divergences from the script are listed in
//! `tests/fixtures/replay/README.md` (`statusline-tee`).
//! Test: `statusline_tee_recordings_replay_clean_against_the_port`,
//! `test_statusline_tee_caches_and_passes_through`.

mod account;
#[cfg(test)]
mod tests;

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub use self::account::{account, account_in};
use crate::install_paths;

/// The cache file's name inside the inbox.
pub const CACHE_NAME: &str = "statusline-usage.json";
/// The temp file's name before the pid: `<inbox>/.statusline-usage.<pid>`.
pub const TEMP_PREFIX: &str = ".statusline-usage.";
/// The literal a payload must hold for the cache to be written.
pub const RATE_LIMITS: &[u8] = b"\"rate_limits\"";

/// Where the tee reads and writes, resolved as the script resolves them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// `SUPERVISOR_INBOX_DIR`, else `<checkout>/inbox`.
    pub inbox: PathBuf,
    /// `USAGE_CLAUDE_JSON`, else `<CLAUDE_CONFIG_DIR or
    /// <config dir>/.trusty-tools/trusty-mpm/claude-config>/.claude.json`,
    /// the config dir from [`install_paths::config_dir`]; `None` when that
    /// default does not resolve (the account is then empty).
    pub claude_json: Option<PathBuf>,
    /// `TM_BIN`, else `$HOME/.cargo/bin/tm`.
    pub tm: PathBuf,
}

impl Paths {
    /// The script's three paths from `env`, with `checkout` standing for
    /// the script's `<scripts>/..`.
    ///
    /// Why: the script reads `${VAR:-default}`, so a variable set to the
    /// empty string counts as unset; the binary has no script directory, so
    /// its working directory (the Architect checkout) stands for `<scripts>/..`.
    /// What: each value is used verbatim when non-empty. `.claude.json` is
    /// appended to the config dir as text, as the shell does. An unset
    /// `HOME` reads as empty (the script stops on it under `set -u`). The
    /// claude-config default comes from [`default_claude_config`].
    /// Test: `paths_follow_the_script_defaults_and_treat_empty_as_unset`,
    /// `default_tm_is_home_cargo_bin_tm_and_never_a_path_lookup`,
    /// `default_claude_json_is_the_scripts_path_for_a_plain_home`.
    pub fn resolve(env: &dyn Fn(&str) -> Option<OsString>, checkout: &Path) -> Self {
        let set = |k: &str| env(k).filter(|v| !v.is_empty());
        let home = env("HOME").unwrap_or_default();
        let under_home = |rest: &str| {
            let mut p = home.clone();
            p.push(rest);
            PathBuf::from(p)
        };
        let inbox =
            set("SUPERVISOR_INBOX_DIR").map_or_else(|| checkout.join("inbox"), PathBuf::from);
        let claude_json = set("USAGE_CLAUDE_JSON").map(PathBuf::from).or_else(|| {
            let mut dir = match set("CLAUDE_CONFIG_DIR") {
                Some(dir) => dir,
                None => default_claude_config(&home, env)?.into_os_string(),
            };
            dir.push("/.claude.json");
            Some(PathBuf::from(dir))
        });
        let tm = set("TM_BIN").map_or_else(|| under_home("/.cargo/bin/tm"), PathBuf::from);
        Self {
            inbox,
            claude_json,
            tm,
        }
    }
}

/// The claude-config dir tm uses: `<config dir>/.trusty-tools/trusty-mpm/
/// claude-config`, the config dir from [`install_paths::config_dir`].
///
/// Why: the one config reader decides where tm's claude-config lives, so
/// `TRUSTY_MPM_CONFIG_DIR` and `install.toml` move it here as they move it
/// for tm and the poller (#12030 P3a; path-literal gate, #11821).
/// What: `None` when `home` is empty (no install file is read relative to the
/// working directory) or when `config_dir` refuses its input (a relative
/// env value, a broken `install.toml`); the error is traced at debug level.
/// With neither override the result is `$HOME/.trusty-tools/trusty-mpm/
/// claude-config`, the script's default.
/// Test: `default_claude_json_is_the_scripts_path_for_a_plain_home`,
/// `default_claude_json_follows_install_paths_overrides`,
/// `an_unresolvable_claude_config_fails_open_with_an_empty_account`.
fn default_claude_config(
    home: &OsString,
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    if home.is_empty() {
        return None;
    }
    let get = |k: &str| env(k).and_then(|v| v.into_string().ok());
    match install_paths::config_dir(Path::new(home), &get) {
        Ok(base) => Some(base.path.join(".trusty-tools/trusty-mpm/claude-config")),
        Err(e) => {
            tracing::debug!(error = %e, "claude-config dir did not resolve");
            None
        }
    }
}

/// A cache step that failed; [`run`] drops it (the script's `2>/dev/null || true`).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TeeError {
    /// The temp file could not be created.
    #[error("create {}: {source}", path.display())]
    Create {
        /// The temp file.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// The temp file could not be written; it was removed.
    #[error("write {}: {source}", path.display())]
    Write {
        /// The temp file.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// The temp file could not be renamed onto the cache; it was removed.
    #[error("rename onto {}: {source}", path.display())]
    Rename {
        /// The cache file.
        path: PathBuf,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

/// `raw` as `payload=$(cat)` holds it: NUL bytes dropped, then every
/// trailing `\n` stripped (a `\r` stays).
pub fn payload_of(mut raw: Vec<u8>) -> Vec<u8> {
    raw.retain(|b| *b != 0);
    while raw.last() == Some(&b'\n') {
        raw.pop();
    }
    raw
}

/// Whether `payload` holds the literal `"rate_limits"`; no JSON parse.
pub fn has_rate_limits(payload: &[u8]) -> bool {
    payload.windows(RATE_LIMITS.len()).any(|w| w == RATE_LIMITS)
}

/// Writes `<inbox>/statusline-usage.json` as `account\npayload\n` through
/// `<inbox>/.statusline-usage.<pid>`.
///
/// Why: the poller reads the cache while the tee writes it, so the write
/// goes to a temp file and is renamed into place.
/// What: create, write, rename. A failed write or rename removes the temp
/// file (the script leaves it; see the README's divergence list).
/// Postcondition: on `Ok` the cache holds exactly the bytes above and no
/// temp file is left; on `Err` the cache is as it was.
/// Test: `a_missing_inbox_fails_open_and_tm_still_runs`,
/// `a_cache_path_that_is_a_directory_fails_open_and_leaves_no_temp_file`,
/// `a_temp_path_that_is_a_directory_fails_open`.
pub fn write_cache(inbox: &Path, pid: u32, account: &[u8], payload: &[u8]) -> Result<(), TeeError> {
    let tmp = inbox.join(format!("{TEMP_PREFIX}{pid}"));
    let mut body = Vec::with_capacity(account.len() + payload.len() + 2);
    body.extend_from_slice(account);
    body.push(b'\n');
    body.extend_from_slice(payload);
    body.push(b'\n');
    let mut file = File::create(&tmp).map_err(|source| TeeError::Create {
        path: tmp.clone(),
        source,
    })?;
    if let Err(source) = file.write_all(&body) {
        let _ = std::fs::remove_file(&tmp);
        return Err(TeeError::Write { path: tmp, source });
    }
    drop(file);
    let cache = inbox.join(CACHE_NAME);
    if let Err(source) = std::fs::rename(&tmp, &cache) {
        let _ = std::fs::remove_file(&tmp);
        return Err(TeeError::Rename {
            path: cache,
            source,
        });
    }
    Ok(())
}

/// The script's cache block: nothing without `"rate_limits"`, else the
/// account from [`account`] and [`write_cache`].
pub fn cache_step(paths: &Paths, pid: u32, payload: &[u8]) -> Result<(), TeeError> {
    if !has_rate_limits(payload) {
        return Ok(());
    }
    let acct = paths
        .claude_json
        .as_deref()
        .map(account)
        .unwrap_or_default();
    write_cache(&paths.inbox, pid, &acct, payload)
}

/// The shell's exit code for a command it could not start: 127 when the
/// file is not there, else 126.
///
/// Why: bash answers 127 for a missing command and 126 for one it found but
/// could not run (no execute bit, a directory, a missing `#!` interpreter).
/// What: `NotFound` is 127 unless `tm` names a path that exists.
/// Test: `exec_failures_map_to_the_shell_codes`.
fn spawn_failure_code(tm: &Path, e: &io::Error) -> i32 {
    let named_path = tm.as_os_str().as_bytes().contains(&b'/');
    if e.kind() == io::ErrorKind::NotFound && !(named_path && tm.exists()) {
        127
    } else {
        126
    }
}

/// Runs `tm statusline ARGS...` with `payload` on its stdin and returns its
/// exit code, `128 + n` for a signal `n`.
///
/// Why: the status line is tm's; the tee only feeds it.
/// What: tm inherits stdout and stderr. A write error on its stdin (tm did
/// not read it, EPIPE) is ignored, so the code is tm's. A start failure
/// prints one line to stderr and answers [`spawn_failure_code`].
/// Test: `tm_exit_codes_and_signals_pass_through`,
/// `tm_not_reading_stdin_keeps_its_exit_code`.
pub fn run_tm(tm: &Path, args: &[OsString], payload: &[u8]) -> i32 {
    let spawned = Command::new(tm)
        .arg("statusline")
        .args(args)
        .stdin(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            eprintln!("trusty-architect-statusline-tee: {}: {e}", tm.display());
            return spawn_failure_code(tm, &e);
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        // A tm that exits without reading closes the pipe; its code still counts.
        let _ = stdin.write_all(payload);
    }
    match child.wait() {
        Ok(status) => status
            .code()
            .or_else(|| status.signal().map(|n| 128 + n))
            .unwrap_or(1),
        Err(e) => {
            eprintln!("trusty-architect-statusline-tee: wait for tm: {e}");
            1
        }
    }
}

/// The whole tee: read `stdin`, cache fail-open, run tm.
///
/// Why: see the module doc.
/// What: a stdin read error keeps the bytes read before it and prints one
/// line, as `cat` does; a cache error is dropped (traced at debug level);
/// the return is [`run_tm`]'s code.
/// Test: `test_statusline_tee_caches_and_passes_through`,
/// `a_missing_inbox_fails_open_and_tm_still_runs`.
pub fn run(args: &[OsString], paths: &Paths, stdin: &mut dyn Read, pid: u32) -> i32 {
    let mut raw = Vec::new();
    if let Err(e) = stdin.read_to_end(&mut raw) {
        eprintln!("trusty-architect-statusline-tee: stdin: {e}");
    }
    let payload = payload_of(raw);
    if let Err(e) = cache_step(paths, pid, &payload) {
        tracing::debug!(error = %e, "statusline cache not written");
    }
    run_tm(&paths.tm, args, &payload)
}
