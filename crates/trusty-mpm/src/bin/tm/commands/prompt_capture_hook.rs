//! `tm hook --capture-prompt` — store each human prompt in the owner-profile
//! palace (#9389).
//!
//! Why: owner ruling 91 (2026-10-07). Human prompts lived only in Claude
//! Code's per-session transcripts, so memory recall could not find what the
//! owner asked for or ruled.
//! What: on `UserPromptSubmit`, [`capture`] decides whether a human typed the
//! prompt ([`trusty_mpm::core::prompt_shape`]), reads the preceding assistant
//! question from the transcript tail, and writes one drawer to
//! `owner-profile` / `prompts` over the trusty-memory socket with a bounded
//! timeout. Every outcome is one ledger row
//! ([`trusty_mpm::core::prompt_capture::append_outcome`]).
//!
//! FAIL-OPEN, NEVER SILENT ON A FAILED WRITE: every arm exits 0 and prints
//! nothing on stdout (a `UserPromptSubmit` hook's stdout becomes context). A
//! refused or failed write is counted in the ledger and logged on stderr; the
//! refused arm's log line holds no prompt text and no daemon text. Nothing is
//! queued for a retry.
//! Test: `prompt_capture_hook_tests.rs`.

use std::ffi::OsString;
use std::io::{Read as _, Write};
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use trusty_common::memory_rpc::{
    MemoryRpcError, call_memory_tool_at_raw_with_timeout, resolve_memory_socket,
};
use trusty_mpm::core::config::MpmConfig;
use trusty_mpm::core::memory_verbs::REMEMBER_METHOD;
use trusty_mpm::core::prompt_capture::{
    self as capture_core, CAPTURE_EVENT, Outcome, OutcomeRow, Preceding, PromptContext,
};
use trusty_mpm::core::prompt_capture_transcript::preceding_question;
use trusty_mpm::core::prompt_shape;
use trusty_mpm::core::session_profile;
use trusty_mpm::daemon::bug_report::scrubber::scrub_credentials;

/// The most stdin the hook reads; a larger payload is treated as unreadable.
const MAX_PAYLOAD_BYTES: u64 = 16 * 1024 * 1024;

/// The palace write's bound. The registered hook timeout is larger.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// The log line prefix.
const LOG_PREFIX: &str = "tm hook --capture-prompt";

/// What one capture reads from its process.
///
/// Why: the decision and the write are tested against a tempdir root, a fake
/// socket and a captured log, with no process-global state.
pub(crate) struct Capture<'a> {
    /// Environment lookup.
    pub env: &'a dyn Fn(&str) -> Option<OsString>,
    /// The user config, read only to resolve the session profile.
    pub config: &'a dyn Fn() -> MpmConfig,
    /// The tmux session of the hook's pane.
    pub tmux: &'a dyn Fn() -> Option<String>,
    /// The framework root the ledger lives under; `None` when unresolved.
    pub root: Option<PathBuf>,
    /// The trusty-memory socket, or why it could not be resolved.
    pub socket: Result<PathBuf, String>,
    /// The palace write's bound.
    pub timeout: Duration,
    /// The capture time.
    pub now: DateTime<Utc>,
}

/// Run the hook against the process. Always returns `Ok`, so `tm` exits 0.
///
/// Test: `a_human_prompt_is_stored_with_room_metadata_and_expiry`.
pub(crate) async fn capture_prompt_hook() -> anyhow::Result<()> {
    let mut raw = String::new();
    let stdin = std::io::stdin()
        .take(MAX_PAYLOAD_BYTES)
        .read_to_string(&mut raw)
        .map(|_| raw)
        .ok();
    let env = |name: &str| std::env::var_os(name);
    let tmux = || {
        std::env::var_os("TMUX_PANE")
            .and_then(|pane| trusty_mpm::core::turn_task_stamp::tmux_session(&pane))
    };
    let inputs = Capture {
        env: &env,
        config: &MpmConfig::load_default,
        tmux: &tmux,
        root: trusty_mpm::core::paths::FrameworkPaths::try_default()
            .ok()
            .map(|p| p.root),
        socket: resolve_memory_socket().map_err(|e| e.to_string()),
        timeout: WRITE_TIMEOUT,
        now: Utc::now(),
    };
    capture(&inputs, stdin, &mut std::io::stderr()).await;
    Ok(())
}

/// One capture: decide, write, count, log. Returns how it ended.
///
/// Why: see the module doc.
/// What: [`plan`] picks a skip or the `memory_remember` arguments. A skip
/// writes nothing to the palace. A write goes to `socket` through
/// [`call_memory_tool_at_raw_with_timeout`], inside an outer `timeout` too:
/// `status: "stored"` is [`Outcome::Stored`]; the secret gate's refusal is
/// [`Outcome::Refused`]; a missing socket, a transport error, a daemon error,
/// a timeout or any other answer is [`Outcome::Failed`]. Each outcome is one
/// ledger row; a refused or failed one is also one `log` line.
/// Test: `prompt_capture_hook_tests.rs`.
pub(crate) async fn capture(
    c: &Capture<'_>,
    stdin: Option<String>,
    log: &mut dyn Write,
) -> Outcome {
    let (outcome, reason) = match plan(c, stdin) {
        Err(reason) => (Outcome::Skipped, reason),
        Ok(params) => write(c, params).await,
    };
    let row = OutcomeRow {
        at: c.now,
        outcome,
        reason: Some(reason.label().to_string()),
    };
    // #9389: the ledger is the count; a ledger that will not take the row is logged.
    let counted = match &c.root {
        Some(root) => capture_core::append_outcome(root, &row).map_err(|e| e.to_string()),
        None => Err("the framework root is unresolved".to_string()),
    };
    if let Err(e) = &counted {
        let _ = writeln!(log, "{LOG_PREFIX}: outcome not counted: {e}");
    }
    let total = || {
        c.root
            .as_deref()
            .map_or(0, |root| capture_core::count_outcomes(root, outcome))
    };
    match (outcome, &reason) {
        (Outcome::Refused, _) => {
            // #9389 (Architect ruling A): no prompt text, no daemon text.
            let _ = writeln!(
                log,
                "{LOG_PREFIX}: trusty-memory's secret gate refused the prompt; nothing stored \
                 (refused total {})",
                total()
            );
        }
        (Outcome::Failed, Reason::Failed { category, detail }) => {
            let _ = writeln!(
                log,
                "{LOG_PREFIX}: the palace write failed ({category}): {}; nothing stored \
                 (failed total {})",
                scrub_credentials(detail),
                total()
            );
        }
        _ => {}
    }
    outcome
}

/// Why a capture ended as it did; its label is the ledger's `reason`.
#[derive(Debug)]
pub(crate) enum Reason {
    /// Not a human prompt, or not this hook's event.
    Skip(&'static str),
    /// Written.
    Stored,
    /// The secret gate refused it.
    Refused,
    /// The write failed; `detail` is logged, never stored in the ledger.
    Failed {
        /// A fixed category.
        category: &'static str,
        /// What failed, for the log.
        detail: String,
    },
}

impl Reason {
    fn label(&self) -> &'static str {
        match self {
            Self::Skip(label) => label,
            Self::Stored => "stored",
            Self::Refused => "secret_gate",
            Self::Failed { category, .. } => category,
        }
    }
}

/// The `memory_remember` arguments for a human prompt, or why there are none.
///
/// What: skips, in order: a sub-agent (`CLAUDE_MPM_SUB_AGENT` or a payload
/// `agent_id`), an unreadable payload, an event other than
/// [`CAPTURE_EVENT`], an Architect session, a non-human prompt
/// ([`prompt_shape::skip_reason`]) and a short non-answer with no preceding
/// question.
/// Test: `each_skip_shape_stores_nothing`.
fn plan(c: &Capture<'_>, stdin: Option<String>) -> Result<Value, Reason> {
    let env = c.env;
    if env(trusty_common::claude_config::CLAUDE_MPM_SUB_AGENT_ENV_VAR).is_some() {
        return Err(Reason::Skip("sub_agent"));
    }
    let payload: Value = stdin
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .ok_or(Reason::Skip("no_payload"))?;
    if !payload["agent_id"].is_null() {
        return Err(Reason::Skip("sub_agent"));
    }
    if payload["hook_event_name"].as_str() != Some(CAPTURE_EVENT) {
        return Err(Reason::Skip("other_event"));
    }
    let project_env = env(session_profile::PROJECT_DIR_ENV);
    let profile = session_profile::hook_profile(
        env(session_profile::SESSION_PROFILE_ENV),
        project_env.clone(),
        c.config,
    );
    if profile.is_architect() {
        return Err(Reason::Skip("architect"));
    }
    let prompt = payload["prompt"].as_str().unwrap_or_default();
    if let Some(reason) = prompt_shape::skip_reason(prompt) {
        return Err(Reason::Skip(reason.label()));
    }
    let transcript = payload["transcript_path"].as_str().map(str::to_string);
    let tail = transcript
        .as_deref()
        .and_then(|path| preceding_question(std::path::Path::new(path), prompt).ok());
    let preceding = match &tail {
        Some(t) if t.question.is_some() => {
            Preceding::Question(t.question.clone().unwrap_or_default())
        }
        _ => Preceding::Pointer {
            offset: tail.as_ref().map(|t| t.len),
        },
    };
    if matches!(preceding, Preceding::Pointer { .. }) && prompt_shape::is_short_non_answer(prompt) {
        return Err(Reason::Skip("short_non_answer"));
    }
    let tmux = (c.tmux)();
    let session_name = env("TM_SESSION_NAME")
        .map(|s| s.to_string_lossy().trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| tmux.clone());
    let ctx = PromptContext {
        project: project_env.map(|p| p.to_string_lossy().into_owned()),
        session_name,
        tmux,
        session_id: payload["session_id"].as_str().map(str::to_string),
        transcript,
    };
    Ok(capture_core::remember_params(
        prompt, &ctx, &preceding, c.now,
    ))
}

/// Send one `memory_remember`, bounded, and classify the answer.
async fn write(c: &Capture<'_>, params: Value) -> (Outcome, Reason) {
    let socket = match &c.socket {
        Ok(socket) => socket,
        Err(e) => return failed("socket_unresolved", e.clone()),
    };
    let call = call_memory_tool_at_raw_with_timeout(socket, REMEMBER_METHOD, params, c.timeout);
    match tokio::time::timeout(c.timeout, call).await {
        Err(_) => failed("timeout", format!("no answer within {:?}", c.timeout)),
        Ok(Ok(body)) if body["status"].as_str() == Some("stored") => {
            (Outcome::Stored, Reason::Stored)
        }
        Ok(Ok(body)) => failed(
            "not_stored",
            format!("status {:?}", body["status"].as_str().unwrap_or("-")),
        ),
        Ok(Err(e)) if capture_core::is_secret_refusal(&e) => (Outcome::Refused, Reason::Refused),
        Ok(Err(e)) if e.chain().any(|c| c.is::<MemoryRpcError>()) => {
            failed("rejected", format!("{e:#}"))
        }
        Ok(Err(e)) => failed("unreachable", format!("{e:#}")),
    }
}

fn failed(category: &'static str, detail: String) -> (Outcome, Reason) {
    (Outcome::Failed, Reason::Failed { category, detail })
}

#[cfg(test)]
#[path = "prompt_capture_hook_tests.rs"]
mod tests;
