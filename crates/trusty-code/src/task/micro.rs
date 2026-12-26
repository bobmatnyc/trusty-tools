//! Micro mode: one run, one tool, one short prompt (#13775).
//!
//! Why: an agent that can write its own helper scripts needs little more than a
//! shell, and a short prompt with one tool definition keeps every request small.
//! What: [`check_request`] refuses a `task.run` that micro mode cannot honour,
//! and [`for_run`] gives the run its prompt and its one tool,
//! [`SandboxedBashTool`]. `task::executor` runs the same agent loop for every
//! mode, so the permission gate, trusty-mpm's guard, the deadline, the events
//! and the stored conversation are the ones normal mode has.
//! Test: `task::micro_tests`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use crate::agent_loop::DropFile;
use crate::agents::{AgentConfig, ResolveAgentError};
use crate::binding::ProjectBinding;
use crate::mode::HarnessMode;
use crate::permissions::config::{RuleBody, RuleDecision};
use crate::provider::resolve_deadline_secs;
use crate::run_task::delegate_bash_timeout;
use crate::session::SessionRegistry;
use crate::task::result_capture::finish_with_failure;
use crate::task::{TaskRunParams, micro_root};
use crate::tools::{BASH_TOOL_NAME, SandboxError, SandboxedBashTool, ToolExecutor, ToolRegistry};

/// The turn cap of a micro run that sets none.
const DEFAULT_MAX_TURNS: u32 = 40;

/// Why a run cannot use micro mode. None of these reaches a model.
#[derive(Debug, thiserror::Error)]
pub(super) enum MicroError {
    #[error("micro mode needs a project: its shell may write only there")]
    NoProject,
    #[error("micro mode refuses the project {}: it is the root of the file system", .0.display())]
    FileSystemRoot(PathBuf),
    #[error(
        "micro mode refuses the project {}: it is the home directory {} or holds it",
        .root.display(),
        .home.display()
    )]
    HoldsHome { root: PathBuf, home: PathBuf },
    #[error(
        "micro mode cannot determine the home directory, so it cannot tell whether the project \
         holds it: {0}"
    )]
    UnknownHome(String),
    #[error("micro mode cannot load the agent: {0}")]
    Agent(#[from] ResolveAgentError),
    #[error("micro mode gives an agent only `bash`, which `{agent}` may not use")]
    NoBash { agent: String },
    #[error(
        "micro mode gives an agent only `bash`, but `{agent}` has a permission rule for `{rule}`"
    )]
    OtherRule { agent: String, rule: String },
    #[error("micro mode cannot set up its sandbox: {0}")]
    Sandbox(#[from] SandboxError),
    #[error("micro mode cannot use its sandbox: {0}")]
    Probe(String),
}

/// What a micro run uses in place of the normal prompt and tools.
pub(super) struct MicroRun {
    pub(super) prompt: String,
    pub(super) tools: ToolRegistry,
    /// Where the agent asks to drop old turns.
    pub(super) drop_file: DropFile,
}

/// Refuse a `task.run` request that [`for_run`] would refuse later.
///
/// Why: the caller gets the reason as the answer to its request, and no session
/// is started. [`for_run`] still decides for the run itself.
/// Test: `task_run_refuses_what_micro_mode_cannot_honour`.
pub(super) async fn check_request(
    binding: &ProjectBinding,
    agents_dir: &Path,
    agent_name: &str,
) -> Result<(), MicroError> {
    let root = binding.root().ok_or(MicroError::NoProject)?;
    let agent = crate::agents::resolve_agent(agents_dir, agent_name)?;
    prepare(root, &agent, None).await.map(|_| ())
}

/// End a micro run whose work root [`micro_root::check`] refuses; `false` lets
/// the run go on.
///
/// Why: a run starts by reading every file of its work root, and that must not
/// happen for `/` or a home directory.
/// Test: `a_run_started_on_a_root_that_holds_home_never_calls_the_model`.
pub(super) async fn refuse_root(
    registry: &SessionRegistry,
    params: &TaskRunParams,
    work_root: &Path,
) -> bool {
    if params.mode != HarnessMode::Micro {
        return false;
    }
    let Err(e) = micro_root::check(work_root) else {
        return false;
    };
    finish_with_failure(registry, &params.session_id, &e.to_string()).await;
    true
}

/// The prompt and tool of this run when it is a micro run, `None` otherwise.
///
/// Test: `a_micro_run_has_bash_only_and_ends_on_a_plain_reply`.
pub(super) async fn for_run(
    params: &TaskRunParams,
    work_root: &Path,
    agent: &AgentConfig,
) -> Result<Option<MicroRun>, MicroError> {
    if params.mode != HarnessMode::Micro {
        return Ok(None);
    }
    prepare(work_root, agent, params.deadline_secs)
        .await
        .map(Some)
}

/// The turn cap `mode` uses when the run sets none; `None` is the loop's own.
///
/// Test: `a_micro_run_stops_at_its_turn_cap`.
pub(super) fn default_max_turns(mode: HarnessMode) -> Option<u32> {
    (mode == HarnessMode::Micro).then_some(DEFAULT_MAX_TURNS)
}

/// The prompt and the one tool of a micro run in `work_root`.
///
/// What: refuses an agent micro mode cannot honour and a work root that is `/` or
/// holds the home directory. Then it builds the sandbox and runs an empty command
/// in it, because the platform can refuse a sandbox only when a command starts.
/// Test: `an_agent_micro_mode_cannot_honour_is_refused`,
/// `task_run_refuses_a_project_that_holds_the_home_directory`,
/// `task_run_refuses_the_root_of_the_file_system`,
/// `a_sandbox_that_cannot_be_set_up_fails_the_run`,
/// `micro_bash_cannot_write_outside_the_project`,
/// `task::micro_delegate_tests::a_coder_micro_mode_cannot_honour_is_refused_to_the_pm`.
// #14138: also prepares a micro coder delegated by a normal-mode PM.
pub(super) async fn prepare(
    work_root: &Path,
    agent: &AgentConfig,
    deadline_secs: Option<u64>,
) -> Result<MicroRun, MicroError> {
    check_agent(agent)?;
    micro_root::check(work_root)?;
    let timeout = delegate_bash_timeout(resolve_deadline_secs(deadline_secs));
    let bash = SandboxedBashTool::new(work_root, timeout)?;
    // Opened before any command runs, so no command chooses what it names.
    let drop_file = DropFile::open(bash.temp_dir()).map_err(SandboxError::TempDir)?;
    let probe = bash
        .execute(json!({"command": ":", "timeout_secs": 30}))
        .await;
    if probe.is_error() {
        return Err(MicroError::Probe(probe.content().to_string()));
    }
    let mut tools = ToolRegistry::new();
    tools.register(Arc::new(bash));
    Ok(MicroRun {
        prompt: prompt(work_root),
        tools,
        drop_file,
    })
}

/// Refuse an agent that has no `bash`, or whose permission rules name other
/// tools: micro mode has no such tools, so a rule on them would silently stop
/// protecting anything.
fn check_agent(config: &AgentConfig) -> Result<(), MicroError> {
    let agent = || config.agent.name.clone();
    let allowed = config.tools.as_ref().and_then(|t| t.allowed.as_ref());
    if allowed.is_some_and(|names| !names.iter().any(|name| name == BASH_TOOL_NAME)) {
        return Err(MicroError::NoBash { agent: agent() });
    }
    let rules = config.permissions.iter().flat_map(|map| &map.rules);
    for rule in rules {
        let pattern = rule.glob.pattern();
        if pattern != BASH_TOOL_NAME {
            return Err(MicroError::OtherRule {
                agent: agent(),
                rule: pattern.to_string(),
            });
        }
        if matches!(rule.body, RuleBody::Tool(RuleDecision::Deny)) {
            return Err(MicroError::NoBash { agent: agent() });
        }
    }
    Ok(())
}

/// The whole system prompt of a micro run.
///
/// Why: a session keeps its first run's prompt while each run gets a new temp
/// directory, so the prompt names `$TMPDIR` and never the path.
/// Test: `the_micro_prompt_is_short_and_complete`,
/// `a_second_micro_run_continues_the_session`.
fn prompt(work_root: &Path) -> String {
    let root = work_root.display();
    let rules = if work_root.join("CLAUDE.md").is_file() {
        format!("Read the project's instructions in {root}/CLAUDE.md before you change anything.\n")
    } else {
        String::new()
    };
    format!(
        "You are a software engineer. You work alone on the task in the user's message.\n\
         \n\
         Your only tool is `bash`. Every call starts a new shell in the project directory, \
         {root}. Only files carry over from one call to the next. You may write your own \
         helper scripts and run them.\n\
         \n\
         The shell runs in a sandbox:\n\
         - You can write only in the project directory and in `$TMPDIR`.\n\
         - `$TMPDIR` is deleted when the run ends. Put every file that must last in the \
         project directory.\n\
         - On macOS, plain `mktemp` ignores `TMPDIR`. Use `mktemp \"$TMPDIR/XXXXXX\"`.\n\
         - If a tool writes build output or a cache somewhere else, point it at a place \
         inside the project directory.\n\
         \n\
         After each turn the harness adds a line that starts with `[tcode] Turn`. It gives the \
         turn's number, how full your context is, the cost and the time. To drop old turns \
         from your context, write their numbers to a file: `echo '3 5-7' > \"$TMPDIR/drop\"`. \
         Further lines of that file come back to you as a note.\n\
         \n\
         {rules}\
         Do not commit. Leave your changes in the working tree.\n\
         \n\
         When the task is done, reply with plain text and no tool call. That reply ends \
         the run.\n"
    )
}

/// The id of a session's top-level agent on its events and permission checks.
///
/// Why: `PmGuard` sends trusty-mpm an agent identity for every id except
/// `pm-<session>`, and trusty-mpm judges a call that carries one as a delegated
/// agent's. A micro agent does a delegated writer's work, so it needs another
/// id. Every other mode keeps `pm-<session>`.
/// Test: `tm_sees_a_micro_call_as_a_delegated_writers`.
pub(super) fn top_agent_id(mode: HarnessMode, session_id: &str) -> String {
    match mode {
        HarnessMode::Micro => format!("micro-{session_id}"),
        HarnessMode::DailyDriver | HarnessMode::Parity => format!("pm-{session_id}"),
    }
}
