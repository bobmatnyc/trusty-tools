//! The PM session's `tm hook --capture-prompt` registration (#9389).
//!
//! Why: owner ruling 91 — each human prompt typed into a PM session is stored
//! in the `owner-profile` palace; `UserPromptSubmit` is the event that carries
//! it. The Architect is skipped (Architect ruling, no config flag), and Claude
//! Code fires no `UserPromptSubmit` for a sub-agent.
//! What: [`push_prompt_capture_group`] appends one empty-matcher group
//! invoking `<exe> hook --capture-prompt` onto `UserPromptSubmit`, the shape
//! [`super::architect_hooks::push_standing_rules_groups`] writes;
//! [`is_prompt_capture_hook_command`] lets the strip replace a stale one and
//! remove it when the project becomes an Architect. Only the PM branch of
//! [`super::project_hooks::project_managed_hook_additions_for_profile`] calls
//! the writer.
//! Test: `prompt_capture_hooks_tests.rs`.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::core::prompt_capture::CAPTURE_EVENT;
use crate::core::standalone::hooks::build_tree::CAPTURE_PROMPT_SUFFIX;

/// The hook timeout, in seconds. The hook bounds its palace write at 2 s and
/// its tmux lookup at 2 s.
const CAPTURE_PROMPT_TIMEOUT_SECS: u64 = 10;

/// The exact `tm hook --capture-prompt` group for `exe`.
pub(super) fn prompt_capture_group(exe: &Path) -> Value {
    json!({
        "matcher": "",
        "hooks": [{
            "type": "command",
            "command": format!("{}{CAPTURE_PROMPT_SUFFIX}", exe.display()),
            "timeout": CAPTURE_PROMPT_TIMEOUT_SECS,
        }],
    })
}

/// Append the capture group onto `UserPromptSubmit`, deduped by deep equality.
///
/// Why: appended last, so every other group keeps its bytes and position.
/// What: no `onFailure` — a failed capture lets the prompt through.
/// Test: `pm_sessions_register_the_capture_group_and_the_architect_does_not`.
pub(super) fn push_prompt_capture_group(hooks: &mut Map<String, Value>, exe: &Path) {
    let group = prompt_capture_group(exe);
    let target = hooks
        .entry(CAPTURE_EVENT.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(groups) = target.as_array_mut()
        && !groups.contains(&group)
    {
        groups.push(group);
    }
}

/// Recognise a prompt-capture hook command (#9389).
pub(super) fn is_prompt_capture_hook_command(cmd: &str) -> bool {
    cmd.ends_with(CAPTURE_PROMPT_SUFFIX)
}

#[cfg(test)]
#[path = "prompt_capture_hooks_tests.rs"]
mod tests;
