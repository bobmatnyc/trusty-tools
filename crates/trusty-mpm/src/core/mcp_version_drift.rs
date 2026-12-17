//! Stale trusty-* MCP servers in a running session (#12715).
//!
//! Why: Claude Code spawns each stdio MCP server once, at session launch, and
//! keeps it for the whole session. A `cargo install` that upgrades the binary
//! underneath leaves the session on the old server — a session kept
//! trusty-browser-mcp 0.7.0 after 0.11.0 was installed, and its missing tools
//! read as a product gap. Nothing said the server was out of date.
//! What: a launch record under `~/.trusty-tools/trusty-mpm/mcp-launch-versions/`
//! holds the `--version` of every configured `trusty-*` stdio server, probed
//! when the `claude` process is first seen. It is keyed by that process
//! (`claude-<pid>-<start>.json`), because the servers belong to the process,
//! not to one conversation: `/clear` starts a new session id under the same
//! servers. With no process identity it is keyed by the session id.
//! [`on_prompt`] re-probes the installed binaries and reports each server whose
//! launch version is older, unless its process provably started from the
//! binary installed now (a `/mcp` Reconnect), which refreshes the record. The
//! notice and the `tm doctor` rows are rendered by
//! [`super::mcp_version_drift_render`].
//!
//! FAIL-OPEN, NEVER A FALSE NOTICE: a version that cannot be read — at launch
//! or now — yields no drift for that server, and an unreadable record is no
//! record. NEVER A HIDDEN ONE: an existing record is only ever extended, never
//! replaced by a fresh probe, and a server process that cannot be found keeps
//! its notice. A probe that times out (#13370), or that could not be waited
//! on or drained (#13377), is neither: it is reported as "could not verify"
//! ([`super::mcp_version_drift_probe`]). Automatic
//! restart is out of scope: the notice names the fix.
//! Test: `mcp_version_drift_tests.rs`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::version_staleness::parse_version_triple;

pub use crate::core::mcp_version_drift_probe::{
    Check, Probe, ProbeFailure, Unverified, UnverifiedReason, UnverifiedServer,
    probe_installed_version,
};
use crate::core::mcp_version_drift_probe::{launch_check, now_secs, resolve_unverified};

/// Directory, under the tm state root, holding the launch records.
pub const RECORDS_DIR: &str = "mcp-launch-versions";

/// Tolerance on a process start time: Linux `sysinfo` adds whole-second boot
/// time to the start offset, so a start can read up to 1 s before the truth.
const START_TIME_SLACK_SECS: u64 = 1;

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
    /// The `x.y.z` the running server was started from.
    pub version: String,
}

/// One `claude` process's launch record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRecord {
    /// The session id the record was first written for.
    pub session_id: String,
    /// Every session id seen on this record's servers (`/clear` adds one).
    #[serde(default)]
    pub session_ids: Vec<String>,
    /// The tmux session name, when the session runs in tmux; tm names
    /// managed sessions by it.
    pub session_name: Option<String>,
    /// The `claude` process the servers belong to, when it could be found.
    pub claude: Option<ClaudeIdentity>,
    /// Every server whose launch version could be read.
    pub servers: Vec<LaunchedServer>,
    /// #13370: every server whose launch probe timed out, until resolved.
    #[serde(default)]
    pub unverified: Vec<UnverifiedServer>,
}

impl LaunchRecord {
    /// Whether `session_id` ran on this record's servers.
    fn names(&self, session_id: &str) -> bool {
        self.session_id == session_id || self.session_ids.iter().any(|s| s == session_id)
    }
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

/// The record file for a `claude` process, else for `session_id`, refusing a
/// session id that could escape `dir`.
fn record_path(
    dir: &Path,
    session_id: &str,
    claude: Option<&ClaudeIdentity>,
) -> Result<PathBuf, DriftError> {
    if let Some(c) = claude {
        return Ok(dir.join(format!("claude-{}-{}.json", c.pid, c.start_time)));
    }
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
/// Test: `version_output_parses_name_space_version`.
pub fn parse_version_output(stdout: &str) -> Option<String> {
    stdout
        .split_whitespace()
        .map(|t| t.trim_start_matches('v'))
        .find(|t| parse_version_triple(t).is_some())
        .map(str::to_owned)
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

/// The user config Claude Code reads: `$CLAUDE_CONFIG_DIR/.claude.json`, else
/// `$HOME/.claude.json`.
///
/// Test: `the_default_claude_json_is_read_without_claude_config_dir`.
// #12715 (H4): an unset CLAUDE_CONFIG_DIR means the default file, not none.
pub fn claude_json_path(config_dir: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    match config_dir.filter(|d| !d.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir).join(".claude.json")),
        None => home.map(|h| PathBuf::from(h).join(".claude.json")),
    }
}

/// The server maps of one config value that apply at `cwd`: its top-level
/// `mcpServers` and, for a `.claude.json`, `projects[<cwd>].mcpServers`.
fn scoped_maps<'a>(config: &'a Value, cwd: &Path) -> Vec<&'a Value> {
    let mut maps = vec![config];
    let canonical = cwd.canonicalize().ok();
    for key in [Some(cwd), canonical.as_deref()].into_iter().flatten() {
        if let Some(project) = config
            .get("projects")
            .and_then(|p| p.get(key.to_string_lossy().as_ref()))
        {
            maps.push(project);
        }
    }
    maps
}

/// Every trusty-* stdio server a session at `cwd` was configured with.
///
/// What: the union, first name wins, of tm's composed `--mcp-config` file for
/// `cwd`, the user config `claude_json` (top level and `projects[cwd]`), and
/// `<cwd>/.mcp.json`; each command resolved by [`resolve_command`]. An
/// unreadable file adds nothing.
/// Test: `servers_are_read_from_user_scope_and_project_files`,
/// `the_default_claude_json_is_read_without_claude_config_dir`.
pub fn session_servers(
    cwd: &Path,
    claude_json: Option<&Path>,
    composed: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Vec<(String, PathBuf)> {
    let files: Vec<PathBuf> = [composed, claude_json]
        .into_iter()
        .flatten()
        .map(Path::to_path_buf)
        .chain([cwd.join(crate::core::mcp_config::MCP_JSON)])
        .collect();
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for file in files {
        let Some(config) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            continue;
        };
        for map in scoped_maps(&config, cwd) {
            for (name, command) in trusty_stdio_servers(map) {
                if out.iter().any(|(n, _)| *n == name) {
                    continue;
                }
                if let Some(binary) = resolve_command(&command, path_env) {
                    out.push((name, binary));
                }
            }
        }
    }
    out
}

/// Write `record` to the file its `claude` (else its session id) names.
fn save(dir: &Path, record: &LaunchRecord) -> Result<(), DriftError> {
    let path = record_path(dir, &record.session_id, record.claude.as_ref())?;
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| DriftError::Io { path, source }
    };
    std::fs::create_dir_all(dir).map_err(io(dir))?;
    let body = serde_json::to_vec_pretty(record)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(io(&tmp))?;
    std::fs::rename(&tmp, &path).map_err(io(&path))
}

/// Probe each server's version now and write a fresh record.
///
/// What: a server whose version cannot be read is left out, so it can never
/// raise a notice. A server whose probe timed out (#13370) or failed (#13377)
/// goes to `unverified`, never dropped. Errors: [`DriftError`] for a bad id or a failed write.
/// Test: `a_server_unreadable_at_launch_is_not_recorded`,
/// `an_unwritable_record_dir_is_an_error_not_a_silent_success`,
/// `a_launch_timeout_is_recorded_unverified_and_reported`,
/// `a_probe_wait_error_is_reported_in_the_hook_notice`.
pub fn write_launch_record<R: Into<Probe>>(
    dir: &Path,
    session_id: &str,
    session_name: Option<String>,
    claude: Option<ClaudeIdentity>,
    servers: &[(String, PathBuf)],
    probe: impl Fn(&Path) -> R,
) -> Result<LaunchRecord, DriftError> {
    record_path(dir, session_id, None)?;
    let mut record = LaunchRecord {
        session_id: session_id.to_owned(),
        session_ids: vec![session_id.to_owned()],
        session_name,
        claude,
        servers: Vec::new(),
        unverified: Vec::new(),
    };
    let attempted_at = now_secs();
    for (name, binary) in servers {
        let (budget_ms, failure) = match probe(binary).into() {
            Probe::Version(version) => {
                record.servers.push(LaunchedServer {
                    name: name.clone(),
                    binary: binary.clone(),
                    version,
                });
                continue;
            }
            Probe::Unreadable => continue,
            // #13370: a launch timeout is kept unverified, never dropped as checked.
            Probe::TimedOut(budget) => {
                (u64::try_from(budget.as_millis()).unwrap_or(u64::MAX), None)
            }
            // #13377: so is a launch probe that failed after the spawn.
            Probe::Failed(failure) => (0, Some(failure)),
        };
        record.unverified.push(UnverifiedServer {
            name: name.clone(),
            binary: binary.clone(),
            attempted_at,
            budget_ms,
            failure,
        });
    }
    save(dir, &record)?;
    Ok(record)
}

/// The record for `claude`'s file, `Ok(None)` when absent or unparseable (a
/// corrupt record is no record, never a notice).
///
/// Test: `a_corrupt_record_reads_as_no_record`.
pub fn load_record(
    dir: &Path,
    session_id: &str,
    claude: Option<&ClaudeIdentity>,
) -> Result<Option<LaunchRecord>, DriftError> {
    let path = record_path(dir, session_id, claude)?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(serde_json::from_str(&text).ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(DriftError::Io { path, source }),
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

/// The existing record that covers this call, if any.
///
/// What: `claude`'s own record first. Then a record naming `session_id`: with
/// no `claude` identity now, any such record (#12715 H3: an unidentified call
/// never replaces one); with one, a record that had none (adopted). A record
/// naming the session under ANOTHER `claude` is a restart, not a match.
fn find_record(
    dir: &Path,
    session_id: &str,
    claude: Option<&ClaudeIdentity>,
) -> Result<Option<LaunchRecord>, DriftError> {
    if let Some(c) = claude
        && let Some(record) = load_record(dir, session_id, Some(c))?
    {
        return Ok(Some(record));
    }
    Ok(load_records(dir)
        .into_iter()
        .find(|r| r.names(session_id) && (claude.is_none() || r.claude.is_none())))
}

/// The record covering this call, written fresh only when none exists.
///
/// What: an existing record gains `session_id`, and a record without a
/// `claude` identity is adopted by `claude` (its session-keyed file removed).
/// Returns the record and whether it was just written.
/// Test: `clear_keeps_the_launch_version`,
/// `an_unidentified_claude_never_replaces_the_record`.
pub fn ensure_record<R: Into<Probe>>(
    dir: &Path,
    session_id: &str,
    session_name: Option<String>,
    claude: Option<ClaudeIdentity>,
    servers: impl FnOnce() -> Vec<(String, PathBuf)>,
    probe: impl Fn(&Path) -> R,
) -> Result<(LaunchRecord, bool), DriftError> {
    let Some(mut record) = find_record(dir, session_id, claude.as_ref())? else {
        let record = write_launch_record(dir, session_id, session_name, claude, &servers(), probe)?;
        return Ok((record, true));
    };
    let mut dirty = false;
    if !record.names(session_id) {
        record.session_ids.push(session_id.to_owned());
        dirty = true;
    }
    if record.claude.is_none() && claude.is_some() {
        let old = record_path(dir, &record.session_id, None)?;
        record.claude = claude;
        save(dir, &record)?;
        let _ = std::fs::remove_file(old);
        return Ok((record, false));
    }
    if dirty {
        save(dir, &record)?;
    }
    Ok((record, false))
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
/// What: `probe` reads the installed version; an unreadable one is no drift,
/// a timed-out one is [`UnverifiedReason::TimedOut`] (#13370), a failed one
/// [`UnverifiedReason::ProbeFailed`] (#13377). `refreshed`
/// says whether the server's running process started from the binary
/// installed now; such a server's recorded version is raised to the installed
/// one and it is no drift. Then the record's unverified servers are re-probed
/// (`resolve_unverified`). Returns the findings and whether `record` changed.
/// Test: `a_binary_replaced_under_a_running_server_is_reported`,
/// `a_reconnected_server_clears_the_notice_and_the_row`,
/// `a_server_process_that_cannot_be_found_keeps_its_notice`,
/// `a_probe_timeout_is_reported_not_passed`,
/// `a_probe_wait_error_is_reported_in_the_doctor_row`.
pub fn check_record<R: Into<Probe>>(
    record: &mut LaunchRecord,
    probe: impl Fn(&Path) -> R,
    refreshed: impl Fn(Option<&ClaudeIdentity>, &LaunchedServer) -> bool,
) -> (Check, bool) {
    let probe = |p: &Path| -> Probe { probe(p).into() };
    let claude = record.claude;
    let mut changed = false;
    let mut found = Vec::new();
    let mut unverified = Vec::new();
    for server in &mut record.servers {
        let read = match probe(&server.binary) {
            Probe::Version(v) => Ok(v),
            Probe::Unreadable => continue,
            // #13370: a timeout is "could not verify", never "no drift".
            Probe::TimedOut(budget) => Err(UnverifiedReason::TimedOut(budget)),
            // #13377: so is a probe that could not be waited on or drained.
            Probe::Failed(failure) => Err(UnverifiedReason::ProbeFailed(failure)),
        };
        let installed = match read {
            Ok(v) => v,
            Err(reason) => {
                unverified.push((server.name.clone(), server.binary.clone(), reason));
                continue;
            }
        };
        if !is_older(&server.version, &installed) {
            continue;
        }
        // #12715 (H1): a Reconnect runs the installed binary; the record follows.
        if refreshed(claude.as_ref(), server) {
            server.version = installed;
            changed = true;
            continue;
        }
        found.push(Drift {
            session_id: record.session_id.clone(),
            session_name: record.session_name.clone(),
            server: server.name.clone(),
            running: server.version.clone(),
            installed,
        });
    }
    let mut check = Check {
        drifts: found,
        unverified: Vec::new(),
    };
    for (name, binary, reason) in unverified {
        check.push_unverified(record, &name, &binary, reason);
    }
    changed |= resolve_unverified(record, probe, &refreshed, &mut check);
    (check, changed)
}

/// One prompt's check against the record covering this session.
///
/// What: [`ensure_record`]; a record written just now raises no drift, only
/// its timed-out launch probes (#13370). Otherwise [`check_record`], saving a
/// refreshed version.
/// Test: `a_binary_replaced_under_a_running_server_is_reported`,
/// `a_record_from_another_claude_is_replaced_not_compared`,
/// `a_launch_timeout_is_recorded_unverified_and_reported`.
pub fn on_prompt<R: Into<Probe>>(
    dir: &Path,
    session_id: &str,
    session_name: Option<String>,
    claude: Option<ClaudeIdentity>,
    servers: impl FnOnce() -> Vec<(String, PathBuf)>,
    probe: impl Fn(&Path) -> R,
    refreshed: impl Fn(Option<&ClaudeIdentity>, &LaunchedServer) -> bool,
) -> Result<Check, DriftError> {
    let (mut record, created) =
        ensure_record(dir, session_id, session_name, claude, servers, &probe)?;
    if created {
        return Ok(launch_check(&record));
    }
    let (found, changed) = check_record(&mut record, &probe, refreshed);
    if changed {
        save(dir, &record)?;
    }
    Ok(found)
}

/// `SessionEnd`: remove the record covering this session, except on `/clear`,
/// which keeps the same servers running (#12715 H2).
///
/// Test: `clear_keeps_the_launch_version`.
pub fn end_session(
    dir: &Path,
    session_id: &str,
    claude: Option<ClaudeIdentity>,
    reason: Option<&str>,
) -> Result<(), DriftError> {
    if reason == Some("clear") {
        return Ok(());
    }
    let Some(record) = find_record(dir, session_id, claude.as_ref())? else {
        return Ok(());
    };
    let path = record_path(dir, &record.session_id, record.claude.as_ref())?;
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(DriftError::Io { path, source: e })
        }
        _ => Ok(()),
    }
}

/// Findings across every record whose `claude` is still running, for
/// `tm doctor`; read-only.
///
/// Test: `doctor_skips_a_record_whose_claude_is_gone`,
/// `a_reconnected_server_clears_the_notice_and_the_row`.
pub fn live_drifts<R: Into<Probe>>(
    dir: &Path,
    is_live: impl Fn(&ClaudeIdentity) -> bool,
    probe: impl Fn(&Path) -> R,
    refreshed: impl Fn(Option<&ClaudeIdentity>, &LaunchedServer) -> bool,
) -> Check {
    let mut all = Check::default();
    for mut r in load_records(dir)
        .into_iter()
        .filter(|r| r.claude.as_ref().is_some_and(&is_live))
    {
        let (check, _) = check_record(&mut r, &probe, &refreshed);
        all.drifts.extend(check.drifts);
        all.unverified.extend(check.unverified);
    }
    all
}

/// Whether `server`'s process under `claude` provably runs the installed
/// binary: every matching child started at or after the binary's
/// [`install_time`], less [`START_TIME_SLACK_SECS`].
///
/// What: `false` — keep the notice — with no `claude`, an unreadable install time,
/// or no matching child process. A child matches when one of its first two
/// argv words is the binary's path or basename (a script server runs as
/// `sh <path>`).
/// Test: `an_unfound_server_process_is_not_refreshed`; end to end in
/// `tests/tm_hook_mcp_drift_12715.rs`.
pub fn running_from_installed(claude: Option<&ClaudeIdentity>, server: &LaunchedServer) -> bool {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let Some(c) = claude else {
        return false;
    };
    let Some(installed_at) = install_time(&server.binary) else {
        return false;
    };
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let base = server.binary.file_name();
    let starts: Vec<u64> = sys
        .processes()
        .values()
        .filter(|p| p.parent().map(|pp| pp.as_u32()) == Some(c.pid))
        .filter(|p| {
            p.cmd().iter().take(2).any(|a| {
                let arg = Path::new(a);
                arg == server.binary || (arg.file_name().is_some() && arg.file_name() == base)
            })
        })
        .map(|p| p.start_time())
        .collect();
    // #12715: sysinfo's start time can read up to 1 s early (truncated boot time).
    !starts.is_empty()
        && starts
            .iter()
            .all(|s| s + START_TIME_SLACK_SECS >= installed_at)
}

/// When `binary` was installed: the later of its mtime and its ctime, in
/// seconds since the epoch. `None` when either cannot be read.
///
/// Why: a tarball or `cp -p` install keeps the build's mtime, which predates a
/// server started after the build but before the install. The ctime is set by
/// the kernel on every write, `utimes` and rename, so no install step can
/// backdate it; the mtime is kept in the max for a filesystem whose ctime
/// lags. Failing to read either keeps the notice (fail closed).
/// Test: `a_backdated_install_keeps_the_notice` (integration),
/// `an_unreadable_install_time_keeps_the_notice`.
// #12715 (N1): mtime alone can be backdated by the installer.
pub fn install_time(binary: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(binary).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    let ctime = u64::try_from(meta.ctime()).ok()?;
    Some(mtime.max(ctime))
}

/// The `PATH` a hook resolves server commands against.
pub fn hook_path_env() -> Option<OsString> {
    std::env::var_os("PATH")
}

#[cfg(test)]
#[path = "mcp_version_drift_tests.rs"]
mod tests;
