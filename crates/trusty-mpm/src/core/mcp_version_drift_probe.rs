//! The `--version` probe of the stale-MCP-server check, and what a probe that
//! times out means (#13370).
//!
//! Why: a probe that outlives its budget was read as "no version", so the
//! server passed as "no drift" — at launch it was even left out of the launch
//! record for good. On a loaded host a stale server went unreported with no
//! error.
//! What: [`probe_installed_version`] answers a [`Probe`] that keeps a timeout
//! apart from an unreadable version. A timeout is a [`Unverified`] finding the
//! hook and `tm doctor` report. A server whose launch probe timed out is kept
//! in the record as an [`UnverifiedServer`] until `resolve_unverified` can
//! prove its launch version; it is never recorded as checked.
//! #13377: a probe that could not be waited on (`Wait`) or whose output pipe
//! stayed held open (`PipeHeldOpen`) is a [`ProbeFailure`], handled the same
//! way: reported, never passed.
//! Test: `mcp_version_drift_tests.rs`, `tests/tm_hook_mcp_drift_12715.rs`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::core::bounded_proc::{BoundedError, BoundedOutput, run_bounded};
use crate::core::mcp_version_drift::{
    ClaudeIdentity, Drift, LaunchRecord, LaunchedServer, install_time, parse_version_output,
};

/// Overrides the probe budget, in milliseconds; a positive integer.
pub const BUDGET_ENV: &str = "TRUSTY_MPM_MCP_PROBE_BUDGET_MS";

/// Budget for one `<binary> --version` probe; a hook runs several of them.
pub const DEFAULT_BUDGET: Duration = Duration::from_millis(1500);

/// What one `--version` probe read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// The binary reported this `x.y.z`.
    Version(String),
    /// The binary could not run, failed, or printed no version.
    Unreadable,
    /// The binary did not answer within this budget.
    TimedOut(Duration),
    /// #13377: the bounded run failed after the spawn; the answer is unknown.
    Failed(ProbeFailure),
}

/// Why a probe that ran gave no trustworthy answer (#13377).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProbeFailure {
    /// `waitid` on the probe failed, with this error; its fate is unknown.
    Wait(String),
    /// The probe exited but this pipe stayed held open; its output is incomplete.
    PipeHeldOpen(String),
}

impl std::fmt::Display for ProbeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Wait(e) => write!(f, "could not be waited on (Wait: {e})"),
            Self::PipeHeldOpen(pipe) => write!(
                f,
                "exited but left its {pipe} pipe held open, so its output is incomplete \
                 (PipeHeldOpen)"
            ),
        }
    }
}

impl From<Option<String>> for Probe {
    fn from(version: Option<String>) -> Self {
        version.map_or(Self::Unreadable, Self::Version)
    }
}

/// A server whose launch probe timed out: its launch version is unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnverifiedServer {
    /// The `mcpServers` key.
    pub name: String,
    /// The resolved binary.
    pub binary: PathBuf,
    /// When the probe started, seconds since the epoch.
    pub attempted_at: u64,
    /// The budget the probe ran out of, in milliseconds.
    pub budget_ms: u64,
    /// #13377: set when the probe failed rather than timed out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ProbeFailure>,
}

/// Why a server's drift could not be decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnverifiedReason {
    /// The probe of the installed binary timed out.
    TimedOut(Duration),
    /// #13377: the probe of the installed binary failed after the spawn.
    ProbeFailed(ProbeFailure),
    /// The launch version is unknown and the binary was replaced since, so
    /// the server may run an older version than this installed one.
    LaunchUnknown(String),
}

/// One server whose drift could not be decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unverified {
    /// The session's id.
    pub session_id: String,
    /// The session's tmux name, if any.
    pub session_name: Option<String>,
    /// The server's config name.
    pub server: String,
    /// The binary probed.
    pub binary: PathBuf,
    /// Why it is unverified.
    pub reason: UnverifiedReason,
}

/// One check's findings: stale servers and servers that could not be checked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Check {
    /// Servers running an older version than the one installed.
    pub drifts: Vec<Drift>,
    /// Servers whose version could not be verified.
    pub unverified: Vec<Unverified>,
}

impl Check {
    /// Whether there is nothing to report.
    pub fn is_empty(&self) -> bool {
        self.drifts.is_empty() && self.unverified.is_empty()
    }

    /// Record `reason` for `server` of `record`.
    pub(crate) fn push_unverified(
        &mut self,
        record: &LaunchRecord,
        server: &str,
        binary: &Path,
        reason: UnverifiedReason,
    ) {
        self.unverified.push(Unverified {
            session_id: record.session_id.clone(),
            session_name: record.session_name.clone(),
            server: server.to_owned(),
            binary: binary.to_path_buf(),
            reason,
        });
    }
}

/// The probe budget: `raw` as positive milliseconds, else [`DEFAULT_BUDGET`].
///
/// Test: `the_probe_budget_reads_positive_milliseconds_only`.
pub fn probe_budget(raw: Option<OsString>) -> Duration {
    raw.and_then(|v| v.to_str()?.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map_or(DEFAULT_BUDGET, Duration::from_millis)
}

/// Run `<binary> --version` under the [`BUDGET_ENV`] budget.
///
/// Test: `an_unreadable_installed_version_raises_no_notice`,
/// `a_probe_timeout_is_a_timeout_not_an_unreadable_version`.
pub fn probe_installed_version(binary: &Path) -> Probe {
    probe_with_budget(binary, probe_budget(std::env::var_os(BUDGET_ENV)))
}

/// Run `<binary> --version`, bounded by `budget`, and parse it.
///
/// Test: `a_probe_timeout_is_a_timeout_not_an_unreadable_version`,
/// `a_pipe_held_open_probe_is_reported_in_the_doctor_row`.
pub fn probe_with_budget(binary: &Path, budget: Duration) -> Probe {
    let mut cmd = Command::new(binary);
    cmd.arg("--version");
    probe_outcome(run_bounded(cmd, budget), budget)
}

/// What one bounded `--version` run under `budget` read.
///
/// What: [`Probe::TimedOut`] when the budget ran out; [`Probe::Failed`] when
/// the child could not be waited on or left a pipe held open; else
/// [`Probe::Unreadable`] on a spawn failure, a missing pipe, a non-zero exit
/// or output with no version. The match names every [`BoundedError`] arm, so
/// a new one needs a decision here.
/// Test: `a_probe_wait_error_is_reported_in_the_hook_notice`,
/// `a_pipe_held_open_probe_is_reported_in_the_doctor_row`.
// #13377: the seam that feeds a `Wait` error, which no real child can provoke.
pub(crate) fn probe_outcome(run: Result<BoundedOutput, BoundedError>, budget: Duration) -> Probe {
    match run {
        // #13370: a timeout is "could not verify", never "no version".
        Err(BoundedError::TimedOut) => Probe::TimedOut(budget),
        // #13377: an unknown fate or incomplete output is "could not verify" too.
        Err(BoundedError::Wait(e)) => Probe::Failed(ProbeFailure::Wait(e.to_string())),
        Err(BoundedError::PipeHeldOpen(pipe)) => {
            Probe::Failed(ProbeFailure::PipeHeldOpen(pipe.to_owned()))
        }
        Err(BoundedError::Spawn(_) | BoundedError::NoPipe(_)) => Probe::Unreadable,
        Ok(out) if !out.status.success() => Probe::Unreadable,
        Ok(out) => parse_version_output(&out.stdout).into(),
    }
}

/// Seconds since the epoch, `0` before it.
pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The findings of a record written just now: one per launch probe that
/// timed out or failed.
pub(crate) fn launch_check(record: &LaunchRecord) -> Check {
    let mut check = Check::default();
    for u in &record.unverified {
        // #13377: a failed launch probe is reported by its own reason.
        let reason = match &u.failure {
            Some(failure) => UnverifiedReason::ProbeFailed(failure.clone()),
            None => UnverifiedReason::TimedOut(Duration::from_millis(u.budget_ms)),
        };
        check.push_unverified(record, &u.name, &u.binary, reason);
    }
    check
}

/// Re-probe each server of `record` whose launch probe timed out or failed.
///
/// What: a version is adopted as the launch version only when the binary was
/// installed before the launch probe started, or the server's process
/// provably runs it (`refreshed`); else the server stays unverified and is
/// reported as [`UnverifiedReason::LaunchUnknown`]. A timeout or a failure
/// again is reported; an unreadable version keeps the entry and reports nothing
/// (#12715: no false notice). Returns whether `record` changed.
/// Test: `a_launch_timeout_is_adopted_once_the_unchanged_binary_answers`,
/// `a_launch_timeout_then_an_upgrade_reports_an_unknown_launch_version`.
pub(crate) fn resolve_unverified(
    record: &mut LaunchRecord,
    probe: impl Fn(&Path) -> Probe,
    refreshed: impl Fn(Option<&ClaudeIdentity>, &LaunchedServer) -> bool,
    check: &mut Check,
) -> bool {
    let pending = std::mem::take(&mut record.unverified);
    let before = pending.len();
    for entry in pending {
        let reason = match probe(&entry.binary) {
            Probe::Unreadable => None,
            Probe::TimedOut(budget) => Some(UnverifiedReason::TimedOut(budget)),
            // #13377: the entry stays unverified and is reported again.
            Probe::Failed(failure) => Some(UnverifiedReason::ProbeFailed(failure)),
            Probe::Version(version) => {
                let server = LaunchedServer {
                    name: entry.name.clone(),
                    binary: entry.binary.clone(),
                    version,
                };
                // #13370: only an unchanged binary or a proven restart names the launch version.
                let unchanged = install_time(&entry.binary).is_some_and(|t| t < entry.attempted_at);
                if unchanged || refreshed(record.claude.as_ref(), &server) {
                    record.servers.push(server);
                    continue;
                }
                Some(UnverifiedReason::LaunchUnknown(server.version))
            }
        };
        if let Some(reason) = reason {
            check.push_unverified(record, &entry.name, &entry.binary, reason);
        }
        record.unverified.push(entry);
    }
    record.unverified.len() != before
}
