//! `bash` tool — execute a shell command with timeout enforcement and output capture.
//!
//! Why: The coder agent loop needs to run commands (pytest, cargo test, etc.)
//! and read their output to iterate. Surfacing a non-zero exit code as a
//! recoverable `ToolResult` (not a hard error) lets the LLM read failing test
//! output and self-correct without aborting the loop.
//! What: `BashTool` implements `ToolExecutor`; it runs a command via `sh -c`
//! inside `tokio::process::Command`, enforces a configurable timeout, kills the
//! child (and its process group on Unix) on expiry, drains stdout + stderr
//! (each kept to its first and last 50 KiB, see [`capture`]), and returns the
//! captured output with separate timeout, truncation, signal and exit-code
//! lines.
//! Test: Unit tests live in `bash::tests`; they cover fast success, non-zero
//! exit, timeout-kill, cwd honoring, stdout/stderr truncation, registry
//! registration, and dispatch.

mod capture;
mod sandbox;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;

use crate::tools::traits::{ServiceTier, ToolExecutor, ToolResult};

use capture::{Capture, drain, render};
use sandbox::Sandbox;
pub use sandbox::{SandboxError, SandboxedBashTool};

/// Maximum bytes kept from stdout or stderr; past it, the middle is dropped.
pub(crate) const MAX_OUTPUT_BYTES: usize = 100 * 1024; // 100 KB

/// How long a timed-out call keeps reading what the pipes still hold.
///
/// Why: #13820: a descendant in another session can hold a pipe open after
/// the group kill, so the read after a timeout must be bounded.
const POST_KILL_DRAIN: Duration = Duration::from_millis(250);

/// Default command timeout in seconds.
const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// The tool's registered/advertised name.
///
/// Why: Shared literal between the `ToolExecutor` impl and
/// `crate::verify_gate`'s bash-call scan (#2279), so the two can never drift
/// — mirrors `finish_task::FINISH_TASK_TOOL_NAME`'s existing convention.
/// Test: `bash::tests::name_matches_constant`.
pub const BASH_TOOL_NAME: &str = "bash";

/// Executes arbitrary shell commands on behalf of the coder agent loop.
///
/// Why: Lets the LLM run test suites (pytest, cargo test, etc.), build steps,
/// and diagnostic commands without a separate MCP bridge. Capturing output
/// as a `ToolResult` (not a fatal error) on non-zero exit means the model
/// can read failing test output and iterate.
/// What: Wraps `tokio::process::Command` launched via `sh -c`; enforces a
/// configurable per-call timeout; kills the child process group (POSIX) on
/// expiry; keeps the head and tail of large outputs.
/// Test: `bash::tests::fast_command_exit_zero`, `nonzero_exit_is_recoverable`,
/// `timeout_kills_child`, `cwd_is_honored`, `stdout_truncation`,
/// `registry_registration_and_dispatch`,
/// `output_over_the_cap_keeps_head_and_tail_with_a_marker`,
/// `a_signal_is_not_reported_as_exit_minus_one`,
/// `a_timeout_returns_the_output_captured_so_far`,
/// `a_command_writing_over_1_mib_finishes_without_blocking`.
pub struct BashTool {
    /// Working directory for the spawned process. `None` means inherit the
    /// tcode process's current directory.
    pub working_dir: Option<PathBuf>,
    /// Default timeout applied when the caller does not supply `timeout_secs`.
    pub default_timeout: Duration,
}

impl BashTool {
    /// Construct with an optional working directory and default timeout.
    ///
    /// Why: Callers providing a `RunContext` can inject `working_dir` so the
    /// shell respects the project root without mutating global process state.
    /// What: Stores `working_dir` and `default_timeout`.
    /// Test: Constructed in all `BashTool` tests.
    pub fn new(working_dir: Option<PathBuf>, default_timeout: Duration) -> Self {
        Self {
            working_dir,
            default_timeout,
        }
    }

    /// Construct with default settings (no cwd override, 120 s timeout).
    ///
    /// Why: Convenience constructor for callers that accept process defaults.
    /// What: Delegates to `new(None, DEFAULT_TIMEOUT_SECS seconds)`.
    /// Test: `bash::tests::fast_command_exit_zero`.
    pub fn default_config() -> Self {
        Self::new(None, Duration::from_secs(DEFAULT_TIMEOUT_SECS))
    }
}

#[async_trait]
impl ToolExecutor for BashTool {
    fn name(&self) -> &str {
        BASH_TOOL_NAME
    }

    /// OpenAI-function schema for the bash tool.
    ///
    /// Why: The LLM function-calling loop requires a JSON schema to generate
    /// valid calls. Declaring `command` as required and `timeout_secs` as
    /// optional keeps the schema minimal while supporting per-call overrides.
    /// What: Returns a `{ type: "function", function: { … } }` Value.
    /// Test: Checked via `bash::tests::registry_registration_and_dispatch`.
    fn schema(&self) -> Value {
        // #12707: state this tool's real default, never a fixed 120, so a
        // model that copies the number passes the same value it would omit.
        let timeout_text = format!(
            "Optional timeout in seconds. Omit it to use this run's default of {} s, \
             which suits long builds and test suites. The child process (and its \
             group) is killed on expiry.",
            self.default_timeout.as_secs()
        );
        json!({
            "type": "function",
            "function": {
                "name": "bash",
                "description": "Execute a shell command and return its stdout, stderr, and exit code. Non-zero exit codes are surfaced as recoverable results, not errors — the model should read the output and iterate.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": {
                            "type": "string",
                            "description": "Shell command to run (passed to `sh -c`)."
                        },
                        "timeout_secs": {
                            "type": "integer",
                            "description": timeout_text,
                            "minimum": 1
                        }
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }
            }
        })
    }

    /// Mark as RESTRICTED so ReadOnly/Analytics callers cannot invoke it.
    ///
    /// Why: Shell execution is a privileged capability. Untrusted or
    /// analytics-only callers must not be able to run arbitrary commands.
    /// What: Returns `[ReadOnly, Analytics]` — callers in either tier are
    /// blocked at the registry's `dispatch_for_user` boundary.
    /// Test: Covered by `crate::tools::registry` tier-gating tests; also
    /// checked via `bash::tests::restricted_tiers_includes_readonly_and_analytics`.
    fn restricted_tiers(&self) -> &[ServiceTier] {
        &[ServiceTier::ReadOnly, ServiceTier::Analytics]
    }

    async fn execute(&self, args: Value) -> ToolResult {
        self.run(args, None).await
    }
}

impl BashTool {
    /// Runs one call, confined when `sandbox` is given.
    ///
    /// Why: #13775: one body keeps the timeout, group kill and output capture
    /// the same for the plain and the confined tool.
    /// What: `None` runs `sh -c` as the user. With a sandbox, a command that
    /// cannot be confined is refused before anything is spawned.
    /// Test: `bash::tests`, `bash::sandbox::tests`.
    async fn run(&self, args: Value, sandbox: Option<&Sandbox>) -> ToolResult {
        // ── Parse arguments ────────────────────────────────────────────────
        let Some(command) = args.get("command").and_then(Value::as_str) else {
            return ToolResult::err("bash: missing required 'command' parameter");
        };
        if command.trim().is_empty() {
            return ToolResult::err("bash: 'command' must not be empty");
        }

        let timeout_secs: u64 = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(self.default_timeout.as_secs());
        let call_timeout = Duration::from_secs(timeout_secs);

        // ── Build the subprocess ───────────────────────────────────────────
        let mut cmd = match sandbox {
            None => {
                let mut sh = Command::new("sh");
                sh.arg("-c").arg(command);
                sh
            }
            Some(sandbox) => match sandbox.shell_command(command).await {
                Ok(confined) => confined,
                Err(e) => {
                    return ToolResult::err(format!("bash: command refused, not sandboxed: {e}"));
                }
            },
        };
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        cmd.stdin(std::process::Stdio::null());

        if let Some(ref dir) = self.working_dir {
            cmd.current_dir(dir);
        }

        // On Unix, spawn the child into its own process group so that a
        // timeout kill reaches the entire process tree, not just the shell.
        // SAFETY: `setsid()` is documented async-signal-safe. The closure
        // runs in the forked child after `fork()` but before `exec()`.
        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                // Create a new session; this process becomes the leader of
                // a new process group with pgid == pid.
                if libc::setsid() == -1 {
                    // Non-fatal: fall back to the parent's pgid.
                }
                Ok(())
            });
        }

        // #12707: a dropped future (the agent loop's deadline) kills the shell.
        cmd.kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            // #13775: a sandbox set up in the child reports its failure here.
            Err(e) if sandbox.is_some() => {
                return ToolResult::err(format!(
                    "bash: command refused, cannot start it sandboxed: {e}"
                ));
            }
            Err(e) => {
                return ToolResult::err(format!("bash: failed to spawn command: {e}"));
            }
        };
        // #12707: and the rest of its process group, which `kill_on_drop`
        // does not reach. Disarmed once the child is reaped.
        let mut group_guard = ProcessGroupGuard::new(child.id());

        // Grab the piped handles before consuming `child` in the wait call.
        let mut stdout_handle = child.stdout.take().expect("stdout is piped");
        let mut stderr_handle = child.stderr.take().expect("stderr is piped");

        // ── Read stdout + stderr + wait with timeout ───────────────────────
        // #13820: the captures live outside the timed future, so a timeout
        // still has the bytes read so far.
        let mut stdout_capture = Capture::new(MAX_OUTPUT_BYTES);
        let mut stderr_capture = Capture::new(MAX_OUTPUT_BYTES);
        let run_result = timeout(call_timeout, async {
            // Read both streams to EOF concurrently, so neither pipe fills.
            let ((), (), wait_res) = tokio::join!(
                drain(&mut stdout_handle, &mut stdout_capture),
                drain(&mut stderr_handle, &mut stderr_capture),
                async {
                    let reaped = child.wait().await;
                    // #12707: the pgid may be reused once the shell is
                    // reaped, even while a descendant still holds stdout.
                    group_guard.disarm();
                    reaped
                }
            );
            wait_res
        })
        .await;

        match run_result {
            // ── Timed out ─────────────────────────────────────────────────
            Err(_elapsed) => {
                // Kill the child's entire process group on Unix so background
                // processes spawned by the shell are also reaped.
                #[cfg(unix)]
                {
                    if let Some(pid) = child.id() {
                        // SAFETY: `kill` is a safe POSIX syscall. The pid value
                        // comes from the kernel; `i32::try_from` is fallible but
                        // realistically cannot overflow for valid process IDs.
                        if let Ok(signed_pid) = i32::try_from(pid) {
                            // Negative pgid means "kill the whole process group".
                            unsafe {
                                libc::kill(-signed_pid, libc::SIGKILL);
                            }
                        }
                    }
                }
                // Always attempt child.kill() as a fallback (handles non-Unix
                // or the case where setsid failed and we fall back to the child
                // itself).
                let _ = child.kill().await;
                // #13820: report the real status, or none, never a made-up code.
                let status = child.wait().await.ok();
                group_guard.disarm();
                // #13820: take what the pipes still buffer, bounded because a
                // descendant outside the group may hold them open.
                let _ = timeout(POST_KILL_DRAIN, async {
                    tokio::join!(
                        drain(&mut stdout_handle, &mut stdout_capture),
                        drain(&mut stderr_handle, &mut stderr_capture)
                    )
                })
                .await;

                // #13820: keep the output captured so far.
                let report = render(&stdout_capture, &stderr_capture, status, true);
                ToolResult::err(format!(
                    "bash: command timed out after {timeout_secs}s and was killed\ncommand: {command}\n\n{report}"
                ))
            }

            // ── Completed (exit 0 or non-zero) ────────────────────────────
            Ok(Ok(status)) => {
                // The shell exited on its own; its group is not ours to kill.
                group_guard.disarm();
                // Non-zero exit is a *recoverable* result (failing pytest output
                // should be fed back to the model, not abort the loop).
                // #13820: a signal is its own line, not exit code -1.
                ToolResult::ok(render(
                    &stdout_capture,
                    &stderr_capture,
                    Some(status),
                    false,
                ))
            }

            // ── IO error from wait() ───────────────────────────────────────
            Ok(Err(io_err)) => {
                ToolResult::err(format!("bash: IO error while waiting for child: {io_err}"))
            }
        }
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Kills a spawned command's process group when dropped while armed.
///
/// Why: #12707: the agent loop's deadline drops `BashTool::execute` before the
/// tool's own timeout arm runs. The child is `setsid`'d, so `kill_on_drop`
/// reaches only the shell and its descendants orphan.
/// What: holds the child's pid, which is its pgid after `setsid`; `Drop` sends
/// `SIGKILL` to `-pgid` unless [`ProcessGroupGuard::disarm`] ran first (the
/// child was reaped). A no-op off Unix or when the pid is unknown.
/// Test: `bash::tests::dropped_execute_kills_the_process_group`.
struct ProcessGroupGuard {
    pgid: Option<i32>,
}

impl ProcessGroupGuard {
    fn new(pid: Option<u32>) -> Self {
        Self {
            pgid: pid.and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 0),
        }
    }

    /// The child was reaped; dropping must not signal a group id that the
    /// kernel may reuse.
    fn disarm(&mut self) {
        self.pgid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            // SAFETY: `kill` is async-signal-safe and touches no memory; a
            // negative id targets the process group the child leads.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}
