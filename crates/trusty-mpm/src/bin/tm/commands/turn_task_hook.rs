//! `tm hook --turn-task` — the PM's per-turn Intent Ledger task stamp (#11398).
//!
//! Why: the Tasks view books a turn to a task by a `Task: <id>` line in the
//! transcript. The owner ruled that the PM harness stamps the current task into
//! every turn, read from what the PM set through datg.
//! What: [`turn_task_hook`] reads the `UserPromptSubmit` payload from stdin and
//! prints the `additionalContext` response for the stamp [`pm_turn`] resolves,
//! if any. #12897: for every PM prompt, stamped or not, it also stores the
//! turn's state for the per-turn ledger (`turn_ledger_hook::on_prompt`).
//!
//! FAIL-OPEN, SILENT ON SUCCESS: every arm exits 0, no response blocks the
//! turn, and datg state is only read. The one write is the turn state under
//! the framework root; only its failure prints, one stderr line. A sub-agent
//! (payload `agent_id` or `CLAUDE_MPM_SUB_AGENT`) or an Architect session
//! prints nothing and stores nothing.
//! Test: `tests/tm_hook_turn_task_11398.rs`, `turn_task_hook_tests.rs`.

use std::ffi::OsString;
use std::io::Read as _;

use serde_json::Value;
use trusty_mpm::core::config::MpmConfig;
use trusty_mpm::core::session_profile;
use trusty_mpm::core::turn_task_stamp;

/// The most stdin the hook reads; a larger payload is treated as unreadable.
const MAX_PAYLOAD_BYTES: u64 = 16 * 1024 * 1024;

/// Run the hook against the process environment and stdin. Always returns.
///
/// Test: `a_pm_turn_is_stamped_with_the_current_open_task`.
pub(crate) fn turn_task_hook() {
    let mut raw = String::new();
    let stdin = std::io::stdin()
        .take(MAX_PAYLOAD_BYTES)
        .read_to_string(&mut raw)
        .map(|_| raw);
    let env = |name: &str| std::env::var_os(name);
    let tmux = || env("TMUX_PANE").and_then(|pane| turn_task_stamp::tmux_session(&pane));
    let raw = stdin.ok();
    let turn = pm_turn(env, raw.clone(), MpmConfig::load_default, tmux);
    // #12897: the PM turn's number, transcript offset and task, for the Stop row.
    if let Some((payload, stamp)) = &turn {
        super::turn_ledger_hook::on_prompt(payload, stamp.as_deref());
    }
    let stamp = turn
        .and_then(|(_, stamp)| stamp)
        .map(|stamp| turn_task_stamp::hook_output(&stamp));
    // #12715: the stale-MCP-server notice rides on this turn's response.
    let notice =
        drift_payload(env, raw.as_deref()).and_then(|p| super::mcp_drift_hook::prompt_notice(&p));
    let merged = trusty_mpm::core::mcp_version_drift_render::merge_notice(stamp, notice);
    if let Some(out) = merged {
        println!("{out}");
    }
}

/// The payload the stale-MCP check runs on: a main-agent `UserPromptSubmit`.
///
/// What: `None` for a sub-agent, an unreadable payload or another event.
/// Test: `a_sub_agent_prompt_gets_no_drift_check`.
pub(crate) fn drift_payload(
    env: impl Fn(&str) -> Option<OsString>,
    stdin: Option<&str>,
) -> Option<Value> {
    if env(trusty_common::claude_config::CLAUDE_MPM_SUB_AGENT_ENV_VAR).is_some() {
        return None;
    }
    let payload: Value = serde_json::from_str(stdin?).ok()?;
    (payload["hook_event_name"].as_str() == Some(turn_task_stamp::TURN_TASK_EVENT)
        && payload["agent_id"].is_null())
    .then_some(payload)
}

/// The stdout line for one hook call, or `None` to print nothing.
///
/// Why: the decision lives apart from the process I/O, so every arm is
/// testable without a binary.
/// What: `None` for a sub-agent (`CLAUDE_MPM_SUB_AGENT` or a payload
/// `agent_id`), an unreadable payload, an event other than
/// `UserPromptSubmit`, no `CLAUDE_PROJECT_DIR`, an Architect session
/// or no stamp ([`turn_task_stamp::resolve_stamp`]: the dbatg store over
/// `DBATG_SESSION` and `tmux`, else the datg store over `DATG_SESSION`).
/// Otherwise the JSON of [`turn_task_stamp::hook_output`].
/// Test: `each_fail_open_arm_prints_nothing`, `a_pm_payload_is_stamped`.
// #12897: the hook itself now calls `pm_turn`; this stays the tests' seam.
#[cfg(test)]
pub(crate) fn respond(
    env: impl Fn(&str) -> Option<OsString>,
    stdin: Option<String>,
    config: impl FnOnce() -> MpmConfig,
    tmux: impl FnOnce() -> Option<String>,
) -> Option<String> {
    let (_, stamp) = pm_turn(env, stdin, config, tmux)?;
    Some(turn_task_stamp::hook_output(&stamp?).to_string())
}

/// A main-agent PM prompt's payload and its stamp, or `None` when not one.
///
/// Why (#12897): the turn ledger counts every PM prompt, stamped or not, so
/// the gate and the stamp are returned apart.
/// What: `None` on each arm the test-only `respond` documents except "no
/// stamp", which is `Some((payload, None))`.
/// Test: `each_fail_open_arm_prints_nothing`, `a_pm_payload_is_stamped`.
pub(crate) fn pm_turn(
    env: impl Fn(&str) -> Option<OsString>,
    stdin: Option<String>,
    config: impl FnOnce() -> MpmConfig,
    tmux: impl FnOnce() -> Option<String>,
) -> Option<(Value, Option<String>)> {
    if env(trusty_common::claude_config::CLAUDE_MPM_SUB_AGENT_ENV_VAR).is_some() {
        return None;
    }
    let payload: Value = serde_json::from_str(&stdin?).ok()?;
    if payload["hook_event_name"].as_str() != Some(turn_task_stamp::TURN_TASK_EVENT)
        || !payload["agent_id"].is_null()
    {
        return None;
    }
    let project_env = env(session_profile::PROJECT_DIR_ENV);
    let project = session_profile::hook_project_dir(project_env.clone())?;
    let profile = session_profile::hook_profile(
        env(session_profile::SESSION_PROFILE_ENV),
        project_env,
        config,
    );
    if profile.is_architect() {
        return None;
    }
    // #11398: dbatg (the installed writer) first, datg.py's store as fallback.
    let dbatg_session = env("DBATG_SESSION");
    let datg_session = env("DATG_SESSION");
    let stamp = turn_task_stamp::resolve_stamp(
        &project,
        dbatg_session.as_deref(),
        datg_session.as_deref(),
        tmux,
    );
    Some((payload, stamp))
}

#[cfg(test)]
#[path = "turn_task_hook_tests.rs"]
mod tests;
