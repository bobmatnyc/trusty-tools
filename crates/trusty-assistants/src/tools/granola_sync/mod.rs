//! `granola_sync_status` — is the local meeting-notes sync working? (#12986)
//!
//! Why: one assistant should be able to say whether the local meeting-notes
//! sync runs, from the evidence it leaves on disk, without calling the notes
//! service and without any path or name compiled in. It ships as a skill:
//! only a home holding `skills/granola-sync/` gets the tool.
//! What: [`GranolaSyncConfig`] is the skill's `[config]`: every path, the
//! launch-agent label, the daily-log name prefix and the step name.
//! [`check`] reads the launch-agent plist, lists the meetings directory,
//! reads the probe (state) file and the newest daily logs, each bounded and
//! never following a symlink at the final component, and answers a
//! [`Report`]: counts, dates, the last attempt's outcome from a closed set,
//! and `degraded`. Nothing it reports is a file name, a title or log text.
//! Test: `tests` — the whole fail-closed surface; the skill scoping lives in
//! `ask::skills::catalog::granola_skill_tests`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tools::traits::{ToolExecutor, ToolResult};
use evidence::{EntryKind, Fault, list_dir, read_capped};
use sync_log::{Attempt, LogScan, Outcome};

pub mod evidence;
mod meetings;
pub mod sync_log;

/// The tool's name, as a skill manifest names it.
pub const TOOL_NAME: &str = "granola_sync_status";
/// The largest launch-agent plist read, in bytes.
pub const MAX_PLIST_BYTES: u64 = 64 * 1024;
/// The largest probe (state) file read, in bytes.
pub const MAX_PROBE_BYTES: u64 = 256 * 1024;
/// The largest daily log read, in bytes.
pub const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
/// The most entries one directory listing may hold.
pub const MAX_DIR_ENTRIES: usize = 10_000;
/// The most daily logs read, newest first, to find the last attempt.
pub const MAX_LOGS_SCANNED: usize = 2;

/// Why a skill's `[config]` is refused. The whole skill is then disabled.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("`{0}` must be an absolute path")]
    NotAbsolute(&'static str),
    #[error("`{0}` must not be empty")]
    Empty(&'static str),
    #[error("`{0}` holds a character it may not hold")]
    BadCharacter(&'static str),
}

/// The `granola-sync` skill's `[config]` table. Unknown keys are refused.
///
/// Why: #12986 — every path and name the check uses is the instance's own
/// data, so no user, host or instance value is compiled into the crate.
/// What: four absolute paths (`launch_agent_plist`, `meetings_dir`,
/// `probe_file`, `log_dir`), the plist `Label` to expect, the daily-log
/// file-name prefix (the log is `<prefix>YYYYMMDD.log`) and the step name the
/// log lines carry. [`GranolaSyncConfig::validate`] checks each.
/// Test: `ask::skills::catalog::granola_skill_tests::a_bad_config_disables_the_whole_skill`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GranolaSyncConfig {
    pub launch_agent_plist: PathBuf,
    pub launch_agent_label: String,
    pub meetings_dir: PathBuf,
    pub probe_file: PathBuf,
    pub log_dir: PathBuf,
    pub log_file_prefix: String,
    pub log_step: String,
}

impl GranolaSyncConfig {
    /// `self`, or the first rule it breaks.
    ///
    /// What: each path is absolute; the label and step are non-empty and hold
    /// no control character and no `<`/`>`; the prefix is non-empty and holds
    /// only ASCII letters, digits, `_`, `-` and `.`.
    /// Test: `ask::skills::catalog::granola_skill_tests::a_bad_config_disables_the_whole_skill`.
    pub fn validate(self) -> Result<Self, ConfigError> {
        let paths = [
            ("launch_agent_plist", &self.launch_agent_plist),
            ("meetings_dir", &self.meetings_dir),
            ("probe_file", &self.probe_file),
            ("log_dir", &self.log_dir),
        ];
        for (key, path) in paths {
            if !path.is_absolute() {
                return Err(ConfigError::NotAbsolute(key));
            }
        }
        for (key, text) in [
            ("launch_agent_label", &self.launch_agent_label),
            ("log_step", &self.log_step),
        ] {
            if text.trim().is_empty() {
                return Err(ConfigError::Empty(key));
            }
            if text.chars().any(bad_char) {
                return Err(ConfigError::BadCharacter(key));
            }
        }
        if self.log_file_prefix.is_empty() {
            return Err(ConfigError::Empty("log_file_prefix"));
        }
        if !self.log_file_prefix.bytes().all(prefix_byte) {
            return Err(ConfigError::BadCharacter("log_file_prefix"));
        }
        Ok(self)
    }
}

/// A character a label or step name may not hold.
fn bad_char(c: char) -> bool {
    c.is_control() || c == '<' || c == '>'
}

/// A byte a daily-log prefix may hold.
fn prefix_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// The overall answer. Only `Ok` is not degraded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Every piece of evidence read cleanly and the last attempt succeeded.
    Ok,
    /// The evidence read cleanly and the last attempt recorded a failure.
    SyncFailed,
    /// Some evidence is missing, unreadable or outside its shape.
    CannotVerify,
}

/// What the tool answers. Counts, dates and fixed reasons only.
///
/// Why: #12986 — no file name, meeting title, note text or log text may reach
/// the model; every string here is a fixed reason, a checked date, or a
/// value from a closed set.
/// Test: `tests::a_healthy_sync_is_ok_and_reports_no_names_or_text`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Report {
    pub status: Status,
    pub degraded: bool,
    /// Fixed reasons, `<evidence>: <problem>`; empty when `status` is `ok`.
    pub reasons: Vec<String>,
    pub launch_agent_verified: bool,
    pub week_folders: usize,
    pub meeting_files: usize,
    /// `YYYY-MM-DD`, from the newest meeting file's name.
    pub newest_meeting_date: Option<String>,
    /// The probe file's `last_check`, an ISO-8601 time checked by shape.
    pub probe_last_check: Option<String>,
    /// The probe file's `newest_synced_created_at`, when present.
    pub newest_synced_at: Option<String>,
    pub last_attempt: Option<Attempt>,
}

/// Collects fixed reasons; any reason makes the check degraded.
#[derive(Default)]
struct Reasons(Vec<String>);

impl Reasons {
    fn fault(&mut self, evidence: &'static str, fault: Fault) {
        self.0.push(format!("{evidence}: {fault}"));
    }

    fn note(&mut self, evidence: &'static str, problem: &'static str) {
        self.0.push(format!("{evidence}: {problem}"));
    }
}

/// Run the whole check against `config`'s paths.
///
/// Why: #12986 — the check must fail closed: no evidence, partial evidence or
/// evidence of an unknown shape is "cannot verify", never "ok".
/// What: status is `ok` only when the plist names the label, the meetings
/// directory holds at least one meeting file and nothing unrecognised, the
/// probe file carries a well-formed `last_check`, and the last attempt's
/// outcome is `ok`. A recorded failure with clean evidence is `sync_failed`.
/// Test: `tests::a_missing_launch_agent_plist_degrades`,
/// `tests::an_empty_meetings_directory_degrades`,
/// `tests::a_missing_probe_file_degrades`,
/// `tests::an_attempt_with_no_outcome_degrades`.
pub fn check(config: &GranolaSyncConfig) -> Report {
    let mut reasons = Reasons::default();
    let launch_agent_verified = check_plist(config, &mut reasons);
    let scan = meetings::scan(&config.meetings_dir, &mut reasons);
    let (probe_last_check, newest_synced_at) = check_probe(&config.probe_file, &mut reasons);
    let last_attempt = find_attempt(config, &mut reasons);
    let outcome = last_attempt.as_ref().map(|a| a.outcome);
    match outcome {
        Some(Outcome::Ok) | Some(Outcome::Failed) => {}
        Some(Outcome::NoOutcome) => reasons.note("sync_log", "the last attempt has no outcome"),
        Some(Outcome::Unknown) => reasons.note("sync_log", "the last outcome is unknown"),
        None => reasons.note("sync_log", "no sync attempt found"),
    }
    let status = if !reasons.0.is_empty() {
        Status::CannotVerify
    } else if outcome == Some(Outcome::Ok) {
        Status::Ok
    } else {
        Status::SyncFailed
    };
    if status == Status::SyncFailed {
        reasons.note("sync_log", "the last attempt failed");
    }
    Report {
        status,
        degraded: status != Status::Ok,
        reasons: reasons.0,
        launch_agent_verified,
        week_folders: scan.week_folders,
        meeting_files: scan.meeting_files,
        newest_meeting_date: scan.newest_date,
        probe_last_check,
        newest_synced_at,
        last_attempt,
    }
}

/// True when the plist reads cleanly and its `Label` is the configured one.
fn check_plist(config: &GranolaSyncConfig, reasons: &mut Reasons) -> bool {
    let text = match read_capped(&config.launch_agent_plist, MAX_PLIST_BYTES) {
        Ok(text) => text,
        Err(fault) => {
            reasons.fault("launch_agent_plist", fault);
            return false;
        }
    };
    match plist_label(&text) {
        Some(label) if label == config.launch_agent_label => true,
        Some(_) => {
            reasons.note("launch_agent_plist", "its Label is not the configured one");
            false
        }
        None => {
            reasons.note("launch_agent_plist", "holds no Label string");
            false
        }
    }
}

/// The `<string>` right after `<key>Label</key>` in an XML plist.
fn plist_label(text: &str) -> Option<&str> {
    let (_, after) = text.split_once("<key>Label</key>")?;
    let value = after.trim_start().strip_prefix("<string>")?;
    let (label, _) = value.split_once("</string>")?;
    Some(label)
}

/// The probe file's `last_check` and optional `newest_synced_created_at`.
fn check_probe(path: &Path, reasons: &mut Reasons) -> (Option<String>, Option<String>) {
    let text = match read_capped(path, MAX_PROBE_BYTES) {
        Ok(text) => text,
        Err(fault) => {
            reasons.fault("probe_file", fault);
            return (None, None);
        }
    };
    let Ok(Value::Object(state)) = serde_json::from_str::<Value>(&text) else {
        reasons.note("probe_file", "is not a JSON object");
        return (None, None);
    };
    let last_check = match state.get("last_check").and_then(Value::as_str) {
        Some(stamp) if is_utc_stamp(stamp) => Some(stamp.to_string()),
        _ => {
            reasons.note("probe_file", "has no well-formed last_check");
            None
        }
    };
    let newest = match state.get("newest_synced_created_at") {
        None => None,
        Some(Value::String(stamp)) if is_utc_stamp(stamp) => Some(stamp.clone()),
        Some(_) => {
            reasons.note("probe_file", "has a malformed newest_synced_created_at");
            None
        }
    };
    (last_check, newest)
}

/// True for `YYYY-MM-DDTHH:MM:SS`, optional `.digits`, then `Z` or `±HH:MM`.
pub fn is_utc_stamp(stamp: &str) -> bool {
    let (Some(head), Some(mut rest)) = (stamp.get(..19), stamp.get(19..)) else {
        return false;
    };
    if !sync_log::stamp_shape(head, b'T') {
        return false;
    }
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 || digits > 9 {
            return false;
        }
        rest = &fraction[digits..];
    }
    if rest == "Z" {
        return true;
    }
    let b = rest.as_bytes();
    b.len() == 6
        && matches!(b[0], b'+' | b'-')
        && b[1].is_ascii_digit()
        && b[2].is_ascii_digit()
        && b[3] == b':'
        && b[4].is_ascii_digit()
        && b[5].is_ascii_digit()
}

/// The last attempt in the newest daily logs, newest first. The newest log
/// naming the step decides; an orphan step line there is a reason, not a
/// fall-through to an older log.
/// Test: `tests::an_orphan_step_line_degrades_and_hides_older_logs`.
fn find_attempt(config: &GranolaSyncConfig, reasons: &mut Reasons) -> Option<Attempt> {
    let entries = match list_dir(&config.log_dir, MAX_DIR_ENTRIES) {
        Ok(entries) => entries,
        Err(fault) => {
            reasons.fault("log_dir", fault);
            return None;
        }
    };
    let named: Vec<_> = entries
        .iter()
        .filter(|e| is_daily_log(&e.name, &config.log_file_prefix))
        .collect();
    if named.iter().any(|e| e.kind != EntryKind::File) {
        reasons.note("log_dir", "holds a daily log that is not a regular file");
        return None;
    }
    let mut logs: Vec<&str> = named.iter().map(|e| e.name.as_str()).collect();
    if logs.is_empty() {
        reasons.note("log_dir", "holds no daily log");
        return None;
    }
    // `<prefix>YYYYMMDD.log` sorts by date; read the newest first.
    logs.sort_unstable();
    for name in logs.into_iter().rev().take(MAX_LOGS_SCANNED) {
        let text = match read_capped(&config.log_dir.join(name), MAX_LOG_BYTES) {
            Ok(text) => text,
            Err(fault) => {
                reasons.fault("sync_log", fault);
                return None;
            }
        };
        match sync_log::last_attempt(&text, &config.log_step) {
            LogScan::Attempt(attempt) => return Some(attempt),
            // #12986: the newest log naming the step shows a run with no
            // start; an older log's attempt is not the last one.
            LogScan::Orphan => {
                reasons.note("sync_log", "a step line has no attempt before it");
                return None;
            }
            LogScan::Silent => {}
        }
    }
    None
}

/// True for `<prefix>YYYYMMDD.log`.
fn is_daily_log(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(".log"))
        .is_some_and(|date| date.len() == 8 && sync_log::all_digits(date))
}

/// The `granola_sync_status` tool, reading the paths its skill config names.
///
/// Why: #12986 — the ask registry takes a tool; the check itself is
/// [`check`], blocking file I/O run off the async runtime.
/// What: takes no arguments; answers the [`Report`] as JSON, degraded or not.
/// Test: `ask::skills::catalog::granola_skill_tests::only_the_home_holding_the_skill_gets_the_tool`.
pub struct GranolaSyncTool {
    config: GranolaSyncConfig,
}

impl GranolaSyncTool {
    /// A tool for the checked `config`.
    pub fn new(config: GranolaSyncConfig) -> Self {
        Self { config }
    }

    /// The config this tool reads.
    pub fn config(&self) -> &GranolaSyncConfig {
        &self.config
    }
}

#[async_trait]
impl ToolExecutor for GranolaSyncTool {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": TOOL_NAME,
                "description": "Check whether the local meeting-notes sync is working, from the evidence it leaves on this machine. Read-only. Answers counts, the newest meeting date, the last sync attempt with its outcome, and a `degraded` flag; `cannot_verify` means the evidence is missing or unreadable, never that the sync is fine.",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            }
        })
    }

    async fn execute(&self, _args: Value) -> ToolResult {
        let config = self.config.clone();
        let report = match tokio::task::spawn_blocking(move || check(&config)).await {
            Ok(report) => report,
            Err(_) => return ToolResult::err("the sync check did not finish; cannot verify"),
        };
        match serde_json::to_string(&report) {
            Ok(text) => ToolResult::ok(text),
            Err(e) => ToolResult::err(format!("failed to serialize the sync report: {e}")),
        }
    }
}

#[cfg(test)]
#[path = "granola_sync_tests.rs"]
mod tests;
