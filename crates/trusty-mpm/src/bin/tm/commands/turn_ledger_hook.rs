//! `tm hook` glue for the per-turn ledger (#12897).
//!
//! Why: the PM turn starts at `UserPromptSubmit` (`tm hook --turn-task`) and
//! ends at `Stop` (bare `tm hook`); an agent row is written at each unblocked
//! `SubagentStop`. Each writer joins a hook that already runs, so no hook
//! registration changes.
//! What: [`on_prompt`] stores the turn's state, [`on_pm_stop`] writes the PM
//! row, [`on_agent_stop`] the agent row. Each resolves the framework root
//! through `managed_root::resolve_managed_paths` (the root `tm turns` reads)
//! and the transcript boundary through `session_record::claude_config_dir`.
//! FAIL-OPEN: nothing here writes stdout or changes an exit code; a failure is
//! one stderr line, and a row is never reported as written unless it was.
//! Test: `turn_ledger_hook_tests.rs`; `tests/tm_turn_ledger_12897.rs` end to end.

use std::path::Path;

use serde_json::Value;
use trusty_mpm::core::session_record::claude_config_dir;
use trusty_mpm::core::turn_ledger::{self, Stored, TurnOutcome, TurnState};

/// The framework root the hook writes to and `tm turns` reads from.
fn root() -> Option<std::path::PathBuf> {
    match super::managed_root::resolve_managed_paths(None) {
        Ok(paths) => Some(paths.root),
        Err(e) => {
            eprintln!("tm hook: #12897 turn ledger skipped: no framework root: {e}");
            None
        }
    }
}

/// Store the new PM turn's state at `UserPromptSubmit`.
///
/// What: the caller has already gated this to a main-agent PM prompt.
/// Test: `a_prompt_stores_turn_offset_and_task`.
pub(crate) fn on_prompt(payload: &Value, stamp: Option<&str>) {
    let Some(root) = root() else { return };
    if let Err(e) = on_prompt_in(&root, claude_config_dir().as_deref(), payload, stamp) {
        eprintln!("tm hook: #12897 turn state not stored: {e}");
    }
}

/// [`on_prompt`] against an explicit root and Claude config dir.
pub(crate) fn on_prompt_in(
    root: &Path,
    config_dir: Option<&Path>,
    payload: &Value,
    stamp: Option<&str>,
) -> std::io::Result<TurnState> {
    let session_id = payload["session_id"].as_str().unwrap_or_default();
    let offset = turn_ledger::prompt_offset(config_dir, payload["transcript_path"].as_str());
    let task = stamp.map(turn_ledger::task_from_stamp);
    turn_ledger::begin_turn(root, session_id, offset, task)
}

/// Write the PM row at a main-agent `Stop`.
///
/// Test: `a_pm_stop_without_a_prompt_writes_no_row`.
pub(crate) fn on_pm_stop(payload: Option<&Value>, session_id: &str) {
    let Some(payload) = payload else { return };
    let Some(root) = root() else { return };
    let transcript = payload.get("transcript_path").and_then(Value::as_str);
    let config_dir = claude_config_dir();
    let outcome = turn_ledger::record_pm_stop(&root, config_dir.as_deref(), session_id, transcript);
    report(outcome.as_ref());
}

/// Write the agent row at a `SubagentStop`, unless that stop was blocked.
pub(crate) fn on_agent_stop(
    stdin: &Value,
    agent_id: Option<&str>,
    task: Option<&str>,
    blocked: bool,
) {
    if blocked {
        return;
    }
    let Some(root) = root() else { return };
    let outcome = agent_stop_in(
        &root,
        claude_config_dir().as_deref(),
        stdin,
        agent_id,
        task,
        blocked,
    );
    report(outcome.as_ref());
}

/// [`on_agent_stop`] against an explicit root and Claude config dir.
///
/// Why: a `missing`/`mismatch` stop is blocked once and fires again; the
/// blocked stop writes no row, so the agent's run is counted at the next one.
/// What: `None` for a blocked stop; otherwise the agent row for the parent
/// session (`session_id`), folding `agent_transcript_path` from where this
/// agent's previous row ended, with `task` the stop's bound task.
/// Test: `a_blocked_subagent_stop_writes_no_row_and_the_next_writes_its_rows`.
pub(crate) fn agent_stop_in(
    root: &Path,
    config_dir: Option<&Path>,
    stdin: &Value,
    agent_id: Option<&str>,
    task: Option<&str>,
    blocked: bool,
) -> Option<TurnOutcome> {
    if blocked {
        return None;
    }
    let str_of = |k: &str| stdin.get(k).and_then(Value::as_str);
    turn_ledger::record_agent_stop(
        root,
        config_dir,
        str_of("session_id").unwrap_or_default(),
        agent_id,
        task,
        str_of("agent_transcript_path"),
    )
}

/// One stderr line for a row that was not stored; silent when it was.
fn report(outcome: Option<&TurnOutcome>) {
    match outcome.map(|o| &o.stored) {
        None | Some(Stored::Written) => {}
        Some(Stored::DayFull) => {
            eprintln!("tm hook: #12897 turn row not stored: today's turn ledger is full")
        }
        Some(Stored::Failed(e)) => eprintln!("tm hook: #12897 turn row not written: {e}"),
    }
}

#[cfg(test)]
#[path = "turn_ledger_hook_tests.rs"]
mod tests;
