//! tm's pm-guard on tcode tool calls (#12707).
//!
//! Why: in a tm-managed Claude Code session every tool call passes through
//! `tm hook --pm-guard` as a `PreToolUse` hook, so a command tm's policy
//! refuses never runs. A tcode session tm manages ran its tools with no such
//! check. This module asks the same guard the same question, so a command
//! refused under Claude Code is refused under tcode.
//! What: [`PmGuard`] spawns `tm hook --pm-guard`, writes a Claude Code
//! `PreToolUse` payload on its stdin ([`claude_calls`] maps tcode's tool names
//! and arguments to Claude Code's), and reads the answer the way Claude Code
//! does ([`interpret`]). It fails closed: a `tm` that is absent, cannot start,
//! times out, exits with an unexpected code or prints output tcode cannot
//! parse refuses the call. `PermissionGate::resolve_call` consults it after
//! the agent's permission map, so it can only narrow what the map allows. An
//! `ask` and a `bash` command rewrite (`updatedInput`) come back as a
//! [`GuardDecision`] the gate applies; any other rewrite is refused.
//! Test: `permissions::tests::pm_guard_tests`,
//! `agent_loop::tests::pm_guard`.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;

use crate::session::managed_id::MANAGED_SESSION_ID_ENV;

/// The program tcode runs; resolved on `PATH` like Claude Code's hook command.
pub const TM_PROGRAM: &str = "tm";

/// The arguments of the guard invocation (`tm hook --pm-guard`).
pub const TM_GUARD_ARGS: &[&str] = &["hook", "--pm-guard"];

/// How long one guard call may take before tcode refuses the tool call.
///
/// Why: Claude Code cancels a `PreToolUse` hook 10 s after spawning it, and
/// tm sizes its own 8 s decision deadline inside that window
/// (`pm_guard_refusal::GUARD_DEADLINE`). The same budget keeps the two
/// harnesses' verdicts the same on a slow guard.
/// Test: `a_guard_that_never_answers_is_refused`.
pub const PM_GUARD_TIMEOUT: Duration = Duration::from_secs(10);

/// The exit code Claude Code reads as "block this call, stderr is the reason".
const BLOCKING_EXIT: i32 = 2;

/// The text every fail-closed refusal starts with.
pub const FAIL_CLOSED_PREFIX: &str =
    "tcode refused the call: the tm pm-guard check failed (fail-closed): ";

/// The longest excerpt of unparseable guard output quoted in a refusal.
const EXCERPT_CHARS: usize = 200;

/// Why one guard call produced no verdict. Every variant refuses the call.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PmGuardError {
    /// `tm` is absent or could not be started.
    #[error("`tm hook --pm-guard` could not be started: {0}")]
    Spawn(String),
    /// The payload could not be sent, or the output could not be read.
    #[error("`tm hook --pm-guard` I/O failed: {0}")]
    Io(String),
    /// The guard did not exit inside the budget.
    #[error("`tm hook --pm-guard` did not answer within {0:?}")]
    Timeout(Duration),
    /// The guard exited with a code Claude Code gives no blocking meaning.
    #[error("`tm hook --pm-guard` exited with an unexpected status: {0}")]
    UnexpectedExit(String),
    /// The guard exited 0 but printed something that is not a hook decision.
    #[error("`tm hook --pm-guard` printed output tcode cannot parse: {0}")]
    Unparseable(String),
    /// #12707: the guard rewrote the call (`updatedInput`) in a way tcode
    /// cannot run as Claude Code would.
    #[error("`tm hook --pm-guard` returned an updatedInput tcode cannot apply: {0}")]
    UnappliableRewrite(String),
}

/// One guard answer for one Claude Code call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The guard does not refuse the call.
    Allow,
    /// The guard refuses the call; the text is its reason.
    Deny(String),
    /// The guard asks for a person's approval; the text is its reason.
    Ask(String),
    /// The guard replaced the call's input (`updatedInput`); `ask` is set
    /// when it also asked for approval.
    Rewrite { input: Value, ask: Option<String> },
}

/// The guard's answer for one whole tcode call, which the gate applies.
///
/// Test: `managed_bash_deny_never_dispatches`,
/// `a_lease_rewrite_runs_the_rewritten_command`,
/// `a_headless_ask_is_refused`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardDecision {
    /// Every mapped call is allowed as sent.
    Allow,
    /// Refused: tm's reason, or a [`FAIL_CLOSED_PREFIX`] reason.
    Deny(String),
    /// tm asked for approval; the text is its reason.
    Ask(String),
    /// Run `args` (tcode's arguments with tm's rewrite applied) instead;
    /// `ask` is set when tm also asked for approval.
    Rewrite { args: Value, ask: Option<String> },
}

/// The pm-guard check of one tm-managed run.
///
/// Why: one value per run, shared by the top-level agent's gate and every
/// delegated agent's gate through `PermissionContext`.
/// What: `managed_session_id` is the session tm named; `top_level_agent_id`
/// is the gate agent id of the run's top-level agent, whose calls carry no
/// `agent_id` (Claude Code sends one only for a subagent). `search_path`
/// replaces the child's `PATH`, which is also where `tm` is looked up.
/// Test: `managed_bash_deny_never_dispatches`,
/// `a_subagent_call_carries_its_agent_identity`.
#[derive(Debug, Clone)]
pub struct PmGuard {
    managed_session_id: String,
    top_level_agent_id: String,
    program: OsString,
    search_path: Option<OsString>,
    timeout: Duration,
}

impl PmGuard {
    /// A guard for `managed_session_id`, with tm on the inherited `PATH`.
    pub fn new(
        managed_session_id: impl Into<String>,
        top_level_agent_id: impl Into<String>,
    ) -> Self {
        Self {
            managed_session_id: managed_session_id.into(),
            top_level_agent_id: top_level_agent_id.into(),
            program: OsString::from(TM_PROGRAM),
            search_path: None,
            timeout: PM_GUARD_TIMEOUT,
        }
    }

    /// Run the guard with `path` as its `PATH` (tests: a stub `tm`).
    pub fn with_search_path(mut self, path: impl Into<OsString>) -> Self {
        self.search_path = Some(path.into());
        self
    }

    /// Replace [`PM_GUARD_TIMEOUT`].
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Ask the guard about every Claude Code call `tool` maps to.
    ///
    /// Why: `write_files` writes several files, and Claude Code would have
    /// sent one `Write` per file; each must pass. #12707: tm's lease rule
    /// rewrites a heavy `cargo` build through `updatedInput`, and Claude Code
    /// runs the rewrite, so tcode must too.
    /// What: the first deny, or a [`FAIL_CLOSED_PREFIX`] reason when the guard
    /// failed, wins at once. Otherwise a `bash` rewrite whose only change is
    /// `command` becomes [`GuardDecision::Rewrite`] (see [`rewritten_args`]),
    /// and any other rewrite is refused fail-closed. An `ask` rides along.
    /// Test: `managed_bash_deny_never_dispatches`,
    /// `garbage_guard_output_refuses_the_call`,
    /// `an_unexpected_exit_code_refuses_the_call`,
    /// `a_guard_that_never_answers_is_refused`,
    /// `a_lease_rewrite_runs_the_rewritten_command`,
    /// `an_unappliable_rewrite_is_refused`.
    pub async fn check(
        &self,
        tool: &str,
        args: &Value,
        agent_name: &str,
        agent_id: &str,
        cwd: Option<&Path>,
    ) -> GuardDecision {
        let (mut ask, mut rewrite) = (None, None);
        for (claude_tool, input) in claude_calls(tool, args) {
            let payload = self.payload(&claude_tool, input.clone(), agent_name, agent_id, cwd);
            let step = match self.run(&payload, cwd).await {
                Ok(Verdict::Deny(reason)) => {
                    tracing::warn!(tool = %tool, claude_tool = %claude_tool, "tm pm-guard refused a tcode tool call (#12707) — {reason}");
                    return GuardDecision::Deny(reason);
                }
                Ok(Verdict::Allow) => Ok((None, None)),
                Ok(Verdict::Ask(reason)) => Ok((None, Some(reason))),
                Ok(Verdict::Rewrite {
                    input: updated,
                    ask,
                }) => rewritten_args(tool, args, &input, &updated).map(|new| (new, ask)),
                Err(error) => Err(error),
            };
            match step {
                Ok((new, asked)) => {
                    rewrite = new.or(rewrite);
                    ask = ask.or(asked);
                }
                Err(error) => {
                    tracing::warn!(tool = %tool, claude_tool = %claude_tool, "tm pm-guard check failed; refusing the call (#12707) — {error}");
                    return GuardDecision::Deny(format!("{FAIL_CLOSED_PREFIX}{error}"));
                }
            }
        }
        match (rewrite, ask) {
            (Some(args), ask) => GuardDecision::Rewrite { args, ask },
            (None, Some(reason)) => GuardDecision::Ask(reason),
            (None, None) => GuardDecision::Allow,
        }
    }

    /// The Claude Code `PreToolUse` payload for one call.
    ///
    /// What: `session_id` is the managed id; `agent_id`/`agent_type` are set
    /// only for a call from a delegated agent, as Claude Code sets them only
    /// for a subagent's call.
    /// Test: `managed_bash_deny_never_dispatches`,
    /// `a_subagent_call_carries_its_agent_identity`.
    pub fn payload(
        &self,
        tool_name: &str,
        tool_input: Value,
        agent_name: &str,
        agent_id: &str,
        cwd: Option<&Path>,
    ) -> Value {
        let mut payload = json!({
            "session_id": self.managed_session_id,
            "hook_event_name": "PreToolUse",
            "permission_mode": "default",
            "tool_name": tool_name,
            "tool_input": tool_input,
        });
        if let Some(cwd) = cwd {
            payload["cwd"] = Value::from(cwd.to_string_lossy().into_owned());
        }
        if agent_id != self.top_level_agent_id {
            payload["agent_id"] = Value::from(agent_id);
            payload["agent_type"] = Value::from(agent_name);
        }
        payload
    }

    /// Spawn the guard, send `payload`, and read its verdict.
    async fn run(&self, payload: &Value, cwd: Option<&Path>) -> Result<Verdict, PmGuardError> {
        let body = serde_json::to_vec(payload).map_err(|e| PmGuardError::Io(e.to_string()))?;
        let mut command = tokio::process::Command::new(&self.program);
        command
            .args(TM_GUARD_ARGS)
            .env(MANAGED_SESSION_ID_ENV, &self.managed_session_id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // A timed-out guard is killed when its future is dropped.
            .kill_on_drop(true);
        if let Some(path) = &self.search_path {
            command.env("PATH", path);
        }
        if let Some(dir) = cwd.filter(|dir| dir.is_dir()) {
            command.current_dir(dir);
        }
        let mut child = command
            .spawn()
            .map_err(|e| PmGuardError::Spawn(e.to_string()))?;
        let stdin = child.stdin.take();
        let exchange = async move {
            let write = async move {
                if let Some(mut stdin) = stdin {
                    // A guard that decides without reading all of stdin closes
                    // the pipe; its exit status still decides.
                    if let Err(e) = stdin.write_all(&body).await
                        && e.kind() != std::io::ErrorKind::BrokenPipe
                    {
                        return Err(e);
                    }
                }
                Ok::<(), std::io::Error>(())
            };
            let (written, output) = tokio::join!(write, child.wait_with_output());
            match written {
                Err(e) => Err(PmGuardError::Io(e.to_string())),
                Ok(()) => output.map_err(|e| PmGuardError::Io(e.to_string())),
            }
        };
        let output = tokio::time::timeout(self.timeout, exchange)
            .await
            .map_err(|_| PmGuardError::Timeout(self.timeout))??;
        interpret(output.status.code(), &output.stdout, &output.stderr)
    }
}

/// Read a guard's exit code and output the way Claude Code reads a
/// `PreToolUse` hook's.
///
/// Why: tm prints its refusal as `hookSpecificOutput.permissionDecision =
/// "deny"` on stdout with exit 0, and an allow as exit 0 with no output
/// (`tm` `pm_guard_response::build_pretooluse_deny_response`). Claude Code
/// also blocks on exit 2 with the reason on stderr.
/// What: exit 0 with empty stdout is `Allow`; exit 0 with a JSON object is
/// `Deny` when `hookSpecificOutput.permissionDecision` is `deny` (or the
/// legacy top-level `decision` is `block`), whatever else it carries. #12707:
/// otherwise an `updatedInput` is `Rewrite` (with the `ask` reason when the
/// decision is `ask`), a bare `ask` is `Ask`, and `allow` or no decision is
/// `Allow`. Exit 2 is `Deny` with stderr as the reason.
/// Anything else is an error, so the caller fails closed: another exit code,
/// a signal, non-UTF-8 or non-JSON stdout, a non-object, an unknown decision.
/// Test: `interpret_reads_the_claude_code_hook_contract`.
pub fn interpret(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> Result<Verdict, PmGuardError> {
    match code {
        Some(0) => interpret_stdout(stdout),
        Some(BLOCKING_EXIT) => {
            let reason = String::from_utf8_lossy(stderr).trim().to_string();
            Ok(Verdict::Deny(if reason.is_empty() {
                "tm pm-guard refused the call (exit 2) and gave no reason".to_string()
            } else {
                reason
            }))
        }
        Some(other) => Err(PmGuardError::UnexpectedExit(format!("exit code {other}"))),
        None => Err(PmGuardError::UnexpectedExit(
            "terminated by a signal".to_string(),
        )),
    }
}

/// The exit-0 half of [`interpret`].
fn interpret_stdout(stdout: &[u8]) -> Result<Verdict, PmGuardError> {
    let text = std::str::from_utf8(stdout)
        .map_err(|_| PmGuardError::Unparseable("stdout is not UTF-8".to_string()))?
        .trim();
    if text.is_empty() {
        return Ok(Verdict::Allow);
    }
    let excerpt = || text.chars().take(EXCERPT_CHARS).collect::<String>();
    let value: Value = serde_json::from_str(text)
        .map_err(|e| PmGuardError::Unparseable(format!("{e}: {}", excerpt())))?;
    let Some(object) = value.as_object() else {
        return Err(PmGuardError::Unparseable(format!(
            "not a JSON object: {}",
            excerpt()
        )));
    };
    let hook = object.get("hookSpecificOutput");
    let reason = || hook.and_then(|h| h.get("permissionDecisionReason"));
    let asked = match hook
        .and_then(|h| h.get("permissionDecision"))
        .map(Value::as_str)
    {
        None | Some(Some("allow")) => None,
        Some(Some("ask")) => Some(reason_or(reason(), NO_ASK_REASON)),
        Some(Some("deny")) => return Ok(Verdict::Deny(reason_or(reason(), NO_DENY_REASON))),
        Some(other) => {
            return Err(PmGuardError::Unparseable(format!(
                "unknown permissionDecision {other:?}"
            )));
        }
    };
    if object.get("decision").and_then(Value::as_str) == Some("block") {
        return Ok(Verdict::Deny(reason_or(
            object.get("reason"),
            NO_DENY_REASON,
        )));
    }
    // #12707: a rewrite is not a refusal; the caller decides whether it can
    // run it as Claude Code would.
    match (hook.and_then(|h| h.get("updatedInput")), asked) {
        (Some(input), ask) if !input.is_null() => Ok(Verdict::Rewrite {
            input: input.clone(),
            ask,
        }),
        (_, Some(reason)) => Ok(Verdict::Ask(reason)),
        (_, None) => Ok(Verdict::Allow),
    }
}

/// The reason given for a deny that carried none.
const NO_DENY_REASON: &str = "tm pm-guard refused the call and gave no reason";
/// The reason given for an `ask` that carried none.
const NO_ASK_REASON: &str = "tm pm-guard asked for approval and gave no reason";

/// The guard's reason, or `fallback` when it gave none.
fn reason_or(reason: Option<&Value>, fallback: &str) -> String {
    reason
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

/// tcode's arguments with tm's `updatedInput` applied, or why it cannot be.
///
/// Why (#12707): tm's lease rule (#8261) rewrites a heavy `cargo` build into
/// `tm build-lease …` through `updatedInput`, and Claude Code runs the
/// rewrite. tcode must run the same command, and must not run a rewrite it
/// cannot map back to its own arguments.
/// What: `Ok(None)` when `updated` equals the input tcode sent. For `bash`,
/// an `updated` object with the same keys and values as `sent` except a
/// string `command` gives `args` with that command. Anything else is
/// [`PmGuardError::UnappliableRewrite`], which refuses the call.
/// Test: `rewritten_args_applies_only_a_bash_command_change`.
pub fn rewritten_args(
    tool: &str,
    args: &Value,
    sent: &Value,
    updated: &Value,
) -> Result<Option<Value>, PmGuardError> {
    if updated == sent {
        return Ok(None);
    }
    let refuse = |why: &str| Err(PmGuardError::UnappliableRewrite(format!("`{tool}`: {why}")));
    if tool != "bash" {
        return refuse("tcode applies a rewrite to `bash` only");
    }
    let (Some(sent), Some(updated)) = (sent.as_object(), updated.as_object()) else {
        return refuse("updatedInput is not a JSON object");
    };
    let Some(command) = updated.get("command").and_then(Value::as_str) else {
        return refuse("updatedInput has no string `command`");
    };
    let same_rest = updated.len() == sent.len()
        && sent
            .iter()
            .all(|(key, value)| key == "command" || updated.get(key) == Some(value));
    if !same_rest {
        return refuse("updatedInput changes a field other than `command`");
    }
    let mut new = args.clone();
    let Some(fields) = new.as_object_mut() else {
        return refuse("the call's arguments are not a JSON object");
    };
    fields.insert("command".to_string(), Value::from(command));
    Ok(Some(new))
}

/// Map one tcode tool call to the Claude Code calls it stands for.
///
/// Why: tm's guard decides by Claude Code's tool names and input fields
/// (`Bash.command`, `Write.file_path`, ...), so a tcode name it does not know
/// would pass every rule.
/// What: `bash`→`Bash`, `write_file`→`Write`, `write_files`→one `Write` per
/// file, `edit`→`Edit` (or `Write` for a whole-file `content` replacement),
/// `read_file`→`Read`, `grep`→`Grep`, `glob`→`Glob`, `list_dir`→`LS`. Any
/// other tool is sent under its own name with its own arguments, so the guard
/// still sees every call. Absent fields are omitted, never sent as null.
/// Test: `claude_calls_maps_tcode_tools_to_claude_code_names`.
pub fn claude_calls(tool: &str, args: &Value) -> Vec<(String, Value)> {
    let one = |name: &str, fields: Fields| vec![(name.to_string(), pick(args, fields))];
    match tool {
        "bash" => one("Bash", BASH_FIELDS),
        "write_file" => one("Write", WRITE_FIELDS),
        "write_files" => match args.get("files").and_then(Value::as_array) {
            Some(files) if !files.is_empty() => files
                .iter()
                .map(|file| ("Write".to_string(), pick(file, WRITE_FIELDS)))
                .collect(),
            _ => vec![(tool.to_string(), args.clone())],
        },
        "edit" if is_whole_file_edit(args) => one("Write", WRITE_FIELDS),
        "edit" => one("Edit", EDIT_FIELDS),
        "read_file" => one("Read", READ_FIELDS),
        "grep" => one("Grep", GREP_FIELDS),
        "glob" => one("Glob", GLOB_FIELDS),
        "list_dir" => one("LS", LS_FIELDS),
        _ => vec![(tool.to_string(), args.clone())],
    }
}

/// Claude Code input field, tcode argument field — one table per tool.
type Fields = &'static [(&'static str, &'static str)];
const BASH_FIELDS: Fields = &[("command", "command")];
const WRITE_FIELDS: Fields = &[("file_path", "path"), ("content", "content")];
const EDIT_FIELDS: Fields = &[
    ("file_path", "path"),
    ("old_string", "old_string"),
    ("new_string", "new_string"),
];
const READ_FIELDS: Fields = &[("file_path", "path")];
const GREP_FIELDS: Fields = &[("pattern", "pattern"), ("path", "path"), ("glob", "glob")];
const GLOB_FIELDS: Fields = &[("pattern", "pattern"), ("path", "path")];
const LS_FIELDS: Fields = &[("path", "path")];

/// An `edit` that replaces the whole file (`content`, no `old_string`/`diff`).
fn is_whole_file_edit(args: &Value) -> bool {
    args.get("content").is_some() && args.get("old_string").is_none() && args.get("diff").is_none()
}

/// A JSON object of `claude_key: source[tcode_key]` for each present field.
fn pick(source: &Value, fields: Fields) -> Value {
    let mut out = Map::new();
    for (claude_key, tcode_key) in fields {
        if let Some(value) = source.get(*tcode_key).filter(|v| !v.is_null()) {
            out.insert((*claude_key).to_string(), value.clone());
        }
    }
    Value::Object(out)
}
