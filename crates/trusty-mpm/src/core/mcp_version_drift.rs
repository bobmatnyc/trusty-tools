//! Stale trusty-* MCP servers in a running session (#12715).
//!
//! Why: Claude Code spawns each stdio MCP server once, at session launch, and
//! keeps it for the whole session. A `cargo install` that upgrades the binary
//! underneath leaves the session on the old server — a session kept
//! trusty-browser-mcp 0.7.0 after 0.11.0 was installed, and its missing tools
//! read as a product gap. Nothing said the server was out of date.
//! What: a per-session launch record under
//! `~/.trusty-tools/trusty-mpm/mcp-launch-versions/<session id>.json` holds the
//! `--version` of every configured `trusty-*` stdio server, probed when the
//! session's `claude` process is first seen (its `SessionStart`, else its first
//! prompt). [`drifts`] re-probes the installed binaries and reports each server
//! whose launch version is older. The hook notice and the `tm doctor` rows are
//! rendered by [`super::mcp_version_drift_render`].
//!
//! FAIL-OPEN, NEVER A FALSE NOTICE: a version that cannot be read — at launch
//! or now — yields no drift for that server, and an unreadable record is no
//! record. Automatic restart is out of scope: the notice names the fix.
//! Test: `mcp_version_drift_tests.rs`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::version_staleness::parse_version_triple;

/// Directory, under the tm state root, holding one launch record per session.
pub const RECORDS_DIR: &str = "mcp-launch-versions";

/// Budget for one `<binary> --version` probe; a hook runs several of them.
const PROBE_BUDGET: Duration = Duration::from_millis(1500);

/// Install locations tried after `PATH`, which is minimal inside a hook.
const FALLBACK_BIN_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];

/// Why a launch record could not be written or read.
///
/// Test: `an_unwritable_record_dir_is_an_error_not_a_silent_success`,
/// `a_session_id_with_a_path_separator_is_refused`.
#[derive(Debug, thiserror::Error)]
pub enum DriftError {
    /// The session id cannot name a file (empty, or a character outside
    /// `[A-Za-z0-9._-]`, or a leading dot).
    #[error("session id {0:?} cannot name a launch record")]
    BadSessionId(String),
    /// Reading, creating or writing a record failed.
    #[error("launch record {path}: {source}")]
    Io {
        /// The file or directory involved.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The record would not serialise.
    #[error("launch record encode: {0}")]
    Encode(#[from] serde_json::Error),
}

/// The `claude` process a record belongs to: its pid and start time.
///
/// Why: a restarted session relaunches every MCP server, so a record from a
/// previous `claude` process is not this session's launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeIdentity {
    /// Process id.
    pub pid: u32,
    /// Start time, seconds since the epoch, as `sysinfo` reports it.
    pub start_time: u64,
}

/// One trusty-* stdio server as launched: its config name, binary and version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchedServer {
    /// The `mcpServers` key, e.g. `trusty-browser`.
    pub name: String,
    /// The resolved binary the server was spawned from.
    pub binary: PathBuf,
    /// The `x.y.z` the binary reported when the session launched.
    pub version: String,
}

/// One session's launch record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRecord {
    /// Claude Code's session id (the hook payload's `session_id`).
    pub session_id: String,
    /// The tmux session name, when the session runs in tmux; tm names
    /// managed sessions by it.
    pub session_name: Option<String>,
    /// The `claude` process the servers belong to, when it could be found.
    pub claude: Option<ClaudeIdentity>,
    /// Every server whose launch version could be read.
    pub servers: Vec<LaunchedServer>,
}

/// One server running an older version than the one installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift {
    /// The session's id.
    pub session_id: String,
    /// The session's tmux name, if any.
    pub session_name: Option<String>,
    /// The server's config name.
    pub server: String,
    /// The version the server launched with.
    pub running: String,
    /// The version the installed binary reports now.
    pub installed: String,
}

/// `<root>/mcp-launch-versions`.
pub fn records_dir_at(root: &Path) -> PathBuf {
    root.join(RECORDS_DIR)
}

/// The production records directory, `None` when home is unknown.
pub fn records_dir() -> Option<PathBuf> {
    trusty_common::crate_config::crate_config_dir(crate::core::trusty_tools_config::CRATE_NAME)
        .map(|root| records_dir_at(&root))
}

/// The record file for `session_id`, refusing an id that could escape `dir`.
fn record_path(dir: &Path, session_id: &str) -> Result<PathBuf, DriftError> {
    let ok = !session_id.is_empty()
        && !session_id.starts_with('.')
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        return Err(DriftError::BadSessionId(session_id.to_owned()));
    }
    Ok(dir.join(format!("{session_id}.json")))
}

/// The first `x.y.z` token of a `--version` output, a leading `v` dropped.
///
/// Why: trusty binaries print `<name> <version>`; other tools print `v1.2.3`.
/// What: `None` when no whitespace token parses as a version triple.
/// Test: `version_output_parses_name_space_version`.
pub fn parse_version_output(stdout: &str) -> Option<String> {
    stdout
        .split_whitespace()
        .map(|t| t.trim_start_matches('v'))
        .find(|t| parse_version_triple(t).is_some())
        .map(str::to_owned)
}

/// Run `<binary> --version`, bounded, and parse it.
///
/// What: `None` on a spawn failure, a timeout, a non-zero exit or output with
/// no version — never a guess.
/// Test: `an_unreadable_installed_version_raises_no_notice`.
pub fn probe_installed_version(binary: &Path) -> Option<String> {
    let mut cmd = Command::new(binary);
    cmd.arg("--version");
    let out = crate::core::bounded_proc::run_bounded(cmd, PROBE_BUDGET).ok()?;
    if !out.status.success() {
        return None;
    }
    parse_version_output(&out.stdout)
}

/// Resolve an MCP `command` to a binary: as given when it has a separator,
/// else the first hit on `path_env`, then [`FALLBACK_BIN_DIRS`] and
/// `~/.cargo/bin`.
pub fn resolve_command(command: &str, path_env: Option<&OsStr>) -> Option<PathBuf> {
    if command.contains('/') {
        let path = PathBuf::from(command);
        return path.is_file().then_some(path);
    }
    let mut dirs: Vec<PathBuf> = path_env
        .map(|p| std::env::split_paths(p).collect())
        .unwrap_or_default();
    dirs.extend(FALLBACK_BIN_DIRS.iter().map(PathBuf::from));
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".cargo/bin"));
    }
    dirs.into_iter()
        .map(|d| d.join(command))
        .find(|p| p.is_file())
}

/// The `(name, command)` of every stdio server in `config["mcpServers"]` whose
/// command's basename starts with `trusty-`.
///
/// Test: `only_trusty_stdio_servers_are_tracked`.
pub fn trusty_stdio_servers(config: &Value) -> Vec<(String, String)> {
    let Some(servers) = config.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    servers
        .iter()
        .filter(|(_, entry)| {
            matches!(
                entry.get("type").and_then(Value::as_str),
                None | Some("stdio")
            )
        })
        .filter_map(|(name, entry)| {
            let command = entry.get("command")?.as_str()?;
            let base = Path::new(command).file_name()?.to_str()?;
            base.starts_with("trusty-")
                .then(|| (name.clone(), command.to_owned()))
        })
        .collect()
}

/// Every trusty-* stdio server a session at `cwd` was configured with.
///
/// What: the union, first name wins, of tm's composed `--mcp-config` file for
/// `cwd`, the user scope `<config_dir>/.claude.json`, and `<cwd>/.mcp.json`;
/// each command resolved by [`resolve_command`]. An unreadable file adds
/// nothing.
/// Test: `servers_are_read_from_user_scope_and_project_files`.
pub fn session_servers(
    cwd: &Path,
    config_dir: Option<&Path>,
    composed: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Vec<(String, PathBuf)> {
    let mut files: Vec<PathBuf> = composed.map(Path::to_path_buf).into_iter().collect();
    if let Some(dir) = config_dir {
        files.push(dir.join(".claude.json"));
    }
    files.push(cwd.join(crate::core::mcp_config::MCP_JSON));
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for file in files {
        let Some(config) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            continue;
        };
        for (name, command) in trusty_stdio_servers(&config) {
            if out.iter().any(|(n, _)| *n == name) {
                continue;
            }
            if let Some(binary) = resolve_command(&command, path_env) {
                out.push((name, binary));
            }
        }
    }
    out
}

/// Probe each server's version now and write `session_id`'s record, replacing
/// any earlier one.
///
/// What: a server whose version cannot be read is left out, so it can never
/// raise a notice. Errors: [`DriftError`] for a bad id or a failed write.
/// Test: `a_server_unreadable_at_launch_is_not_recorded`,
/// `an_unwritable_record_dir_is_an_error_not_a_silent_success`.
pub fn write_launch_record(
    dir: &Path,
    session_id: &str,
    session_name: Option<String>,
    claude: Option<ClaudeIdentity>,
    servers: &[(String, PathBuf)],
    probe: impl Fn(&Path) -> Option<String>,
) -> Result<LaunchRecord, DriftError> {
    let path = record_path(dir, session_id)?;
    let record = LaunchRecord {
        session_id: session_id.to_owned(),
        session_name,
        claude,
        servers: servers
            .iter()
            .filter_map(|(name, binary)| {
                Some(LaunchedServer {
                    name: name.clone(),
                    binary: binary.clone(),
                    version: probe(binary)?,
                })
            })
            .collect(),
    };
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| DriftError::Io { path, source }
    };
    std::fs::create_dir_all(dir).map_err(io(dir))?;
    let body = serde_json::to_vec_pretty(&record)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(io(&tmp))?;
    std::fs::rename(&tmp, &path).map_err(io(&path))?;
    Ok(record)
}

/// `session_id`'s record. `Ok(None)` when absent or unparseable (a corrupt
/// record is no record, never a notice).
///
/// Test: `a_corrupt_record_reads_as_no_record`.
pub fn load_record(dir: &Path, session_id: &str) -> Result<Option<LaunchRecord>, DriftError> {
    let path = record_path(dir, session_id)?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(serde_json::from_str(&text).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(DriftError::Io { path, source }),
    }
}

/// Remove `session_id`'s record; an absent one is not an error.
pub fn remove_record(dir: &Path, session_id: &str) -> Result<(), DriftError> {
    let path = record_path(dir, session_id)?;
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(DriftError::Io { path, source: e })
        }
        _ => Ok(()),
    }
}

/// Every readable record in `dir`, sorted by session id.
pub fn load_records(dir: &Path) -> Vec<LaunchRecord> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<LaunchRecord> = entries
        .flatten()
        .filter(|e| e.path().extension() == Some(OsStr::new("json")))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str(&t).ok())
        .collect();
    out.sort_by(|a: &LaunchRecord, b| a.session_id.cmp(&b.session_id));
    out
}

/// Whether `running` is a strictly older version than `installed`. `false`
/// when either does not parse.
pub fn is_older(running: &str, installed: &str) -> bool {
    match (
        parse_version_triple(running),
        parse_version_triple(installed),
    ) {
        (Some(r), Some(i)) => r < i,
        _ => false,
    }
}

/// The servers in `record` whose installed binary now reports a newer version.
///
/// What: `probe` is called once per recorded server; an unreadable installed
/// version is no drift.
/// Test: `a_binary_replaced_under_a_running_server_is_reported`,
/// `equal_versions_raise_no_notice_and_no_row`.
pub fn drifts(record: &LaunchRecord, probe: impl Fn(&Path) -> Option<String>) -> Vec<Drift> {
    record
        .servers
        .iter()
        .filter_map(|s| {
            let installed = probe(&s.binary)?;
            is_older(&s.version, &installed).then(|| Drift {
                session_id: record.session_id.clone(),
                session_name: record.session_name.clone(),
                server: s.name.clone(),
                running: s.version.clone(),
                installed,
            })
        })
        .collect()
}

/// One prompt's check: compare against this `claude`'s launch record, or
/// write that record when there is none yet.
///
/// Why: the record must describe the `claude` process whose servers are
/// running. A record from another process (a restart reusing the session id)
/// or no record at all is replaced by a fresh launch record and raises nothing.
/// What: `Ok(drifts)` against a matching record; `Ok(vec![])` after recording.
/// `servers` is only called when a record is written.
/// Test: `a_binary_replaced_under_a_running_server_is_reported`,
/// `a_record_from_another_claude_is_replaced_not_compared`.
pub fn on_prompt(
    dir: &Path,
    session_id: &str,
    session_name: Option<String>,
    claude: Option<ClaudeIdentity>,
    servers: impl FnOnce() -> Vec<(String, PathBuf)>,
    probe: impl Fn(&Path) -> Option<String>,
) -> Result<Vec<Drift>, DriftError> {
    match load_record(dir, session_id)? {
        Some(record) if record.claude == claude => Ok(drifts(&record, probe)),
        _ => {
            write_launch_record(dir, session_id, session_name, claude, &servers(), probe)?;
            Ok(Vec::new())
        }
    }
}

/// Drifts across every record whose `claude` is still running, for
/// `tm doctor`.
///
/// What: a record with no `claude` identity, or one `is_live` rejects, is
/// skipped — its servers cannot be shown to still run.
/// Test: `doctor_skips_a_record_whose_claude_is_gone`.
pub fn live_drifts(
    dir: &Path,
    is_live: impl Fn(&ClaudeIdentity) -> bool,
    probe: impl Fn(&Path) -> Option<String>,
) -> Vec<Drift> {
    load_records(dir)
        .iter()
        .filter(|r| r.claude.as_ref().is_some_and(&is_live))
        .flat_map(|r| drifts(r, &probe))
        .collect()
}

/// The `PATH` a hook resolves server commands against.
pub fn hook_path_env() -> Option<OsString> {
    std::env::var_os("PATH")
}

#[cfg(test)]
#[path = "mcp_version_drift_tests.rs"]
mod tests;
