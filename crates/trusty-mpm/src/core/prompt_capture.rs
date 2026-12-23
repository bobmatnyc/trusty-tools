//! The `owner-profile` / `prompts` drawer `tm hook --capture-prompt` writes,
//! and the ledger that counts each outcome (#9389).
//!
//! Why: owner ruling 91 (2026-10-07) — every human prompt is kept for 90 days
//! in one owner-level palace room, with where and when it was typed and the
//! question it answered. The issue's signals (prompts stored per day,
//! secret-gate refusals, failed writes) need a count that holds no prompt text.
//! What: [`remember_params`] builds the `memory_remember` arguments;
//! [`is_secret_refusal`] tells a secret-gate refusal from any other failed write;
//! [`append_outcome`] and [`count_outcomes`] keep the JSON Lines ledger under
//! the framework root.
//! Test: `prompt_capture_tests.rs`; the hook end to end in
//! `prompt_capture_hook_tests.rs`.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use trusty_common::memory_rpc::MemoryRpcError;

/// The owner-level palace every captured prompt goes to.
pub const PROMPT_PALACE: &str = "owner-profile";

/// The room captured prompts are filed in; recall excludes it (#9389 PR 1).
pub const PROMPT_ROOM: &str = "prompts";

/// How long a captured prompt is kept.
pub const RETENTION_DAYS: i64 = 90;

/// The hook event the capture runs on.
pub const CAPTURE_EVENT: &str = "UserPromptSubmit";

/// The ledger file under the framework root.
pub const LEDGER_FILE: &str = "prompt-capture.jsonl";

/// The text trusty-memory's secret gate puts in its refusal.
///
/// Why: the gate answers a plain JSON-RPC error (`-32603`) whose message is
/// `FilterReject::PotentialSecret`'s Display; that text is the only signal.
/// Test: `the_secret_marker_matches_trusty_memorys_refusal_text`.
pub const SECRET_REFUSAL_MARKER: &str = "likely secret/credential token";

/// Where and when a prompt was typed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PromptContext {
    /// `CLAUDE_PROJECT_DIR`.
    pub project: Option<String>,
    /// `TM_SESSION_NAME`, else the tmux session.
    pub session_name: Option<String>,
    /// The tmux session of the hook's pane.
    pub tmux: Option<String>,
    /// Claude Code's `session_id`.
    pub session_id: Option<String>,
    /// The payload's `transcript_path`.
    pub transcript: Option<String>,
}

/// What precedes the prompt: the question, or where to look for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preceding {
    /// The assistant question, already cut to its cap.
    Question(String),
    /// No question found: the transcript and its length when read, if known.
    Pointer {
        /// The transcript's length in bytes, `None` when it was unreadable.
        offset: Option<u64>,
    },
}

/// How one capture ended; the ledger's `outcome` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The drawer was written.
    Stored,
    /// trusty-memory's secret gate refused the drawer.
    Refused,
    /// The write failed: no daemon, no socket, an error or a skipped write.
    Failed,
    /// Not a human prompt; nothing was sent.
    Skipped,
}

/// One ledger row. It never holds prompt text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutcomeRow {
    /// When the capture ran.
    pub at: DateTime<Utc>,
    /// How it ended.
    pub outcome: Outcome,
    /// A fixed label: the skip reason or the failure category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// The `memory_remember` arguments for one human prompt.
///
/// Why: see the module doc. `force` skips trusty-memory's quality gates (a
/// short answer and a repeated "yes" are both real prompts); the secret gate
/// still runs under `force` (#2520).
/// What: `palace` [`PROMPT_PALACE`], `room` [`PROMPT_ROOM`], `expires_at`
/// [`RETENTION_DAYS`] after `now`, no `fact_key`. `text` is a header naming
/// project, session, tmux session, UTC time and the preceding question or
/// transcript pointer, a `---` line, then the prompt verbatim. `tags` repeat
/// the metadata for filtering.
/// Test: `the_drawer_carries_room_metadata_and_expiry`,
/// `a_pointer_replaces_a_missing_question`.
pub fn remember_params(
    prompt: &str,
    ctx: &PromptContext,
    preceding: &Preceding,
    now: DateTime<Utc>,
) -> Value {
    let at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let expires = (now + Duration::days(RETENTION_DAYS)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "-".to_string());
    let before = match preceding {
        Preceding::Question(q) => format!("Preceding question: {q}"),
        Preceding::Pointer { offset } => format!(
            "Transcript pointer: session {} in {} at byte {}",
            show(&ctx.session_id),
            show(&ctx.transcript),
            offset.map_or_else(|| "-".to_string(), |o| o.to_string()),
        ),
    };
    let text = format!(
        "Human prompt. Project: {}. Session: {}. Tmux: {}. At: {at}.\n{before}\n---\n{prompt}",
        show(&ctx.project),
        show(&ctx.session_name),
        show(&ctx.tmux),
    );
    let mut tags = vec!["prompt-capture".to_string(), format!("captured_at:{at}")];
    let project_name = ctx
        .project
        .as_deref()
        .and_then(|p| Path::new(p).file_name())
        .map(|n| n.to_string_lossy().into_owned());
    for (key, value) in [
        ("project", project_name.as_ref()),
        ("tm_session", ctx.session_name.as_ref()),
        ("tmux", ctx.tmux.as_ref()),
        ("session_id", ctx.session_id.as_ref()),
    ] {
        if let Some(value) = value {
            tags.push(format!("{key}:{value}"));
        }
    }
    json!({
        "palace": PROMPT_PALACE,
        "room": PROMPT_ROOM,
        "text": text,
        "tags": tags,
        "expires_at": expires,
        "force": true,
    })
}

/// Whether a failed `memory_remember` was the secret gate's refusal.
///
/// What: `true` when the chain carries a [`MemoryRpcError`] whose message
/// holds [`SECRET_REFUSAL_MARKER`]; any other error is a failed write.
/// Test: `a_secret_refusal_is_told_from_other_errors`.
pub fn is_secret_refusal(error: &anyhow::Error) -> bool {
    error
        .chain()
        .filter_map(|e| e.downcast_ref::<MemoryRpcError>())
        .any(|e| e.message.contains(SECRET_REFUSAL_MARKER))
}

/// The ledger under `framework_root`.
pub fn ledger_path(framework_root: &Path) -> PathBuf {
    framework_root.join(LEDGER_FILE)
}

/// Append one row to the ledger, creating it and its directory.
///
/// # Errors
///
/// An I/O error creating the directory or appending the line.
/// Test: `outcomes_are_appended_and_counted`.
pub fn append_outcome(framework_root: &Path, row: &OutcomeRow) -> std::io::Result<()> {
    std::fs::create_dir_all(framework_root)?;
    let mut line = serde_json::to_string(row).map_err(std::io::Error::other)?;
    line.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(ledger_path(framework_root))?
        .write_all(line.as_bytes())
}

/// How many ledger rows have `outcome`; `0` when there is no ledger.
///
/// Test: `outcomes_are_appended_and_counted`.
pub fn count_outcomes(framework_root: &Path, outcome: Outcome) -> usize {
    std::fs::read_to_string(ledger_path(framework_root))
        .map(|text| {
            text.lines()
                .filter_map(|l| serde_json::from_str::<OutcomeRow>(l).ok())
                .filter(|row| row.outcome == outcome)
                .count()
        })
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "prompt_capture_tests.rs"]
mod tests;
