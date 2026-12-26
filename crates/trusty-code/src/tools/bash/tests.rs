//! Tests for `BashTool`.
//!
//! Why: Collects all bash tool tests in a dedicated file so `bash/mod.rs`
//! stays under the 500-line cap while preserving full coverage.
//! What: Fast-path, error-path, timeout, cwd, truncation, signal, full-pipe,
//! registry, and RBAC tier tests.
//! Test: Each `#[tokio::test]` / `#[test]` function is its own test case.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{BASH_TOOL_NAME, BashTool};
use crate::tools::registry::ToolRegistry;
use crate::tools::traits::ToolExecutor;

/// `BashTool::name()` matches the exported [`BASH_TOOL_NAME`] constant.
///
/// Why: `crate::verify_gate`'s bash-call scan (#2279) matches tool calls by
/// this literal; a drift here would silently break that gate.
/// What: Trivial equality assertion.
/// Test: this test.
#[test]
fn name_matches_constant() {
    let tool = BashTool::default_config();
    assert_eq!(tool.name(), BASH_TOOL_NAME);
    assert_eq!(BASH_TOOL_NAME, "bash");
}

/// A fast command (echo) returns captured stdout and exit 0.
///
/// Why: Basic smoke test for the happy path.
/// What: Runs `echo hello`; asserts stdout contains "hello" and exit 0.
/// Test: This test.
#[tokio::test]
async fn fast_command_exit_zero() {
    let tool = BashTool::default_config();
    let result = tool.execute(json!({"command": "echo hello"})).await;
    assert!(
        !result.is_error(),
        "echo should succeed: {}",
        result.content()
    );
    let content = result.content();
    assert!(content.contains("hello"), "stdout must contain 'hello'");
    assert!(content.contains("exit_code: 0"), "exit code must be 0");
}

/// A failing command surfaces the non-zero exit code as a recoverable result.
///
/// Why: The LLM loop must read pytest failures, not abort on them. A non-zero
/// exit must come back as `ToolResult::ok` with the code embedded in the
/// output so the model can read and react.
/// What: Runs `false`; asserts result is not an error variant and content
/// contains "exit_code: 1".
/// Test: This test.
#[tokio::test]
async fn nonzero_exit_is_recoverable() {
    let tool = BashTool::default_config();
    let result = tool.execute(json!({"command": "false"})).await;
    assert!(
        !result.is_error(),
        "non-zero exit must be recoverable ToolResult::ok, not ToolResult::Error"
    );
    assert!(
        result.content().contains("exit_code: 1"),
        "exit code 1 must appear in content, got: {}",
        result.content()
    );
}

/// A custom non-zero exit code is captured correctly.
///
/// Why: Validates that arbitrary exit codes propagate correctly.
/// What: Runs `sh -c 'exit 42'`; asserts content contains "exit_code: 42".
/// Test: This test.
#[tokio::test]
async fn custom_exit_code_is_captured() {
    let tool = BashTool::default_config();
    let result = tool.execute(json!({"command": "sh -c 'exit 42'"})).await;
    assert!(!result.is_error());
    assert!(
        result.content().contains("exit_code: 42"),
        "exit_code 42 must appear, got: {}",
        result.content()
    );
}

/// A sleeping command with a sub-second timeout is killed promptly.
///
/// Why: Without kill logic, a leaked child blocks the test suite.
/// What: Runs `sleep 30` with a 1-second timeout; asserts the call returns
/// well under the sleep duration and the result is an error (timeout).
/// Test: This test.
#[cfg(unix)]
#[tokio::test]
async fn timeout_kills_child() {
    let tool = BashTool::new(None, Duration::from_secs(120));
    let start = Instant::now();
    let result = tool
        .execute(json!({"command": "sleep 30", "timeout_secs": 1}))
        .await;
    let elapsed = start.elapsed();

    assert!(
        result.is_error(),
        "timed-out command must return an error variant"
    );
    assert!(
        result.content().contains("timed out"),
        "error must mention timeout, got: {}",
        result.content()
    );
    // Should return well within the 30-second sleep duration.
    assert!(
        elapsed < Duration::from_secs(10),
        "timeout must fire in under 10 s, took {}ms",
        elapsed.as_millis()
    );
}

/// #12707: dropping `execute` mid-command kills the child's whole process
/// group.
///
/// Why: the agent loop's own deadline drops the tool future before the tool's
/// timeout fires; the child is `setsid`'d, so without a drop guard it orphans.
/// What: runs a shell that records its pgid (`$$`, the session leader) and
/// backgrounds a `sleep`; drops the future once the pgid is written, then
/// asserts no process in that group survives.
/// Test: This test.
#[cfg(unix)]
#[tokio::test]
async fn dropped_execute_kills_the_process_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pgid_file = dir.path().join("pgid");
    let tool = BashTool::new(Some(dir.path().to_path_buf()), Duration::from_secs(120));
    let command = "sleep 30 & echo $$ > pgid.tmp && mv pgid.tmp pgid; wait";
    let mut fut = Box::pin(tool.execute(json!({ "command": command })));

    let pgid: i32 = loop {
        tokio::select! {
            out = &mut fut => panic!("command finished early: {}", out.content()),
            () = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
        if let Ok(raw) = std::fs::read_to_string(&pgid_file)
            && let Ok(pgid) = raw.trim().parse()
        {
            break pgid;
        }
    };
    drop(fut);

    let deadline = Instant::now() + Duration::from_secs(5);
    // SAFETY: signal 0 only probes whether the group exists.
    while unsafe { libc::kill(-pgid, 0) } == 0 {
        assert!(
            Instant::now() < deadline,
            "process group {pgid} survived the dropped tool future"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// #12707: once the shell is reaped, dropping `execute` sends no group kill.
///
/// Why: after the reap the pgid may be reused, so a kill then could hit an
/// unrelated process group. The guard must disarm when `child.wait()`
/// returns, not when the stdout readers finish.
/// What: the shell backgrounds a `sleep` that holds stdout, records its pid
/// and exits. The test drives the future until the shell is reaped (signal 0
/// to its pid fails), drops it, and asserts the `sleep` still runs: a kill
/// sent after the reap would have reached it through the shell's pgid.
/// Test: This test.
#[cfg(unix)]
#[tokio::test]
async fn dropped_execute_after_the_shell_is_reaped_sends_no_kill() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tool = BashTool::new(Some(dir.path().to_path_buf()), Duration::from_secs(120));
    let command = "sleep 30 & echo $! > pid.tmp && echo $$ >> pid.tmp && mv pid.tmp pid";
    let mut fut = Box::pin(tool.execute(json!({ "command": command })));

    let pid_file = dir.path().join("pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    let (sleeper, shell) = loop {
        assert!(Instant::now() < deadline, "the shell was never reaped");
        tokio::select! {
            out = &mut fut => panic!("finished while sleep held stdout: {}", out.content()),
            () = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
        let Ok(raw) = std::fs::read_to_string(&pid_file) else {
            continue;
        };
        let pids: Vec<i32> = raw.lines().filter_map(|l| l.trim().parse().ok()).collect();
        // SAFETY: signal 0 only probes; a zombie still answers, a reaped pid not.
        if let [sleeper, shell] = pids[..]
            && unsafe { libc::kill(shell, 0) } != 0
        {
            break (sleeper, shell);
        }
    };
    drop(fut);

    // A killed sleeper lingers as a zombie until init reaps it, so watch for
    // a second rather than probing once.
    let watch_until = Instant::now() + Duration::from_secs(1);
    let mut alive = true;
    while alive && Instant::now() < watch_until {
        tokio::time::sleep(Duration::from_millis(20)).await;
        // SAFETY: signal 0 only probes.
        alive = unsafe { libc::kill(sleeper, 0) } == 0;
    }
    // SAFETY: SIGKILL cleans up the sleeper this test spawned.
    unsafe {
        libc::kill(sleeper, libc::SIGKILL);
    }
    assert!(
        alive,
        "a group kill reached pgid {shell} after its leader was reaped"
    );
}

/// The working directory is honored for spawned commands.
///
/// Why: The coder loop needs `pwd` to reflect the project root, not the
/// tcode binary's current directory.
/// What: Creates a tempdir, sets it as `working_dir`, runs `pwd`, asserts
/// the output matches.
/// Test: This test.
#[tokio::test]
async fn cwd_is_honored() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let canonical = tmp.path().canonicalize().expect("canonicalize");
    let tool = BashTool::new(Some(canonical.clone()), Duration::from_secs(10));
    let result = tool.execute(json!({"command": "pwd"})).await;
    assert!(
        !result.is_error(),
        "pwd should succeed: {}",
        result.content()
    );
    let content = result.content();
    assert!(
        content.contains(canonical.to_string_lossy().as_ref()),
        "pwd output must contain the tempdir path, got: {content}"
    );
}

/// stdout output exceeding MAX_OUTPUT_BYTES is truncated with a marker.
///
/// Why: Unbounded output would exhaust memory and produce an unusably large
/// LLM context window entry.
/// What: Generates > 100 KB of stdout; asserts the omission marker and the
/// `truncated: stdout` line (#13820).
/// Test: This test.
#[tokio::test]
async fn stdout_truncation() {
    let tool = BashTool::new(None, Duration::from_secs(30));
    // Generate ~110 KB of output (each `yes` line is 2 bytes "y\n").
    // head -c limits to a byte count so we stay deterministic.
    let result = tool
        .execute(json!({"command": "yes | head -c 110000"}))
        .await;
    assert!(
        !result.is_error(),
        "yes|head should succeed: {}",
        result.content()
    );
    let content = result.content();
    assert!(
        content.contains("bytes omitted: output truncated"),
        "output must include the truncation marker, got length={}",
        content.len()
    );
    assert!(
        content.contains("\ntruncated: stdout\n"),
        "the result must state the truncation"
    );
    assert!(
        content.ends_with("exit_code: 0"),
        "exit code must stay last"
    );
}

/// #13820: output over the cap keeps its first and its last lines.
///
/// Why: the end of a build or test log carries the verdict; the old capture
/// kept only the head.
/// What: prints a first line, 300 KB of filler and a last line; asserts both
/// lines survive, the marker sits between them and the result says
/// `truncated: stdout`.
/// Test: This test.
#[tokio::test]
async fn output_over_the_cap_keeps_head_and_tail_with_a_marker() {
    let tool = BashTool::new(None, Duration::from_secs(30));
    let command = "echo FIRST-LINE; yes filler | head -c 300000; echo LAST-LINE";
    let result = tool.execute(json!({ "command": command })).await;
    let content = result.content();
    assert!(!result.is_error(), "{content}");
    let first = content.find("FIRST-LINE").expect("head kept");
    let marker = content
        .find("bytes omitted: output truncated")
        .expect("marker present");
    let last = content.find("LAST-LINE").expect("tail kept");
    assert!(
        first < marker && marker < last,
        "marker must sit between them"
    );
    assert!(content.contains("\ntruncated: stdout\n"), "{content}");
    assert!(
        content.len() < 2 * super::MAX_OUTPUT_BYTES,
        "capture must stay bounded, got {} bytes",
        content.len()
    );
}

/// #13820: a process killed by a signal reports the signal, not exit -1.
///
/// Why: `-1` is a status no process returned; a hook reading it is misled.
/// What: the shell sends itself SIGKILL; asserts `signal: 9` and
/// `exit_code: none`, and no `exit_code: -1`.
/// Test: This test.
#[cfg(unix)]
#[tokio::test]
async fn a_signal_is_not_reported_as_exit_minus_one() {
    let tool = BashTool::new(None, Duration::from_secs(30));
    let result = tool
        .execute(json!({"command": "echo before-signal; kill -9 $$"}))
        .await;
    let content = result.content();
    assert!(!result.is_error(), "{content}");
    assert!(!content.contains("exit_code: -1"), "{content}");
    assert!(content.contains("before-signal"), "{content}");
    assert!(content.contains("\nsignal: 9\n"), "{content}");
    assert!(content.ends_with("exit_code: none"), "{content}");
}

/// #13820: a timeout keeps the output written before it.
///
/// Why: the lines before a hang say where it hung; the old timeout arm
/// returned only an error message.
/// What: prints a line to each stream, then sleeps past a 1 s timeout;
/// asserts an error result that holds both lines, the killing signal and
/// a final `timed_out: true`.
/// Test: This test.
#[cfg(unix)]
#[tokio::test]
async fn a_timeout_returns_the_output_captured_so_far() {
    let tool = BashTool::new(None, Duration::from_secs(120));
    let command = "echo out-before-timeout; echo err-before-timeout >&2; sleep 30";
    let result = tool
        .execute(json!({ "command": command, "timeout_secs": 1 }))
        .await;
    let content = result.content();
    assert!(result.is_error(), "a timeout stays an error: {content}");
    assert!(content.contains("timed out after 1s"), "{content}");
    // The error repeats the command line, so match the rendered sections.
    assert!(
        content.contains("stdout:\nout-before-timeout\n"),
        "{content}"
    );
    assert!(
        content.contains("stderr:\nerr-before-timeout\n"),
        "{content}"
    );
    assert!(content.contains("\nsignal: 9\n"), "{content}");
    assert!(
        content.ends_with("exit_code: none\ntimed_out: true"),
        "{content}"
    );
}

/// #13820: a command writing more than 1 MiB to each stream is not blocked.
///
/// Why: the old reader stopped reading at the cap, so the child blocked on a
/// full pipe until the timeout killed it.
/// What: writes 2 MiB to stdout and 2 MiB to stderr under a 20 s timeout;
/// asserts a completed `exit_code: 0` result, both streams truncated, and a
/// return well inside the timeout.
/// Test: This test.
#[tokio::test]
async fn a_command_writing_over_1_mib_finishes_without_blocking() {
    let tool = BashTool::new(None, Duration::from_secs(120));
    let command = "yes out | head -c 2097152; yes err | head -c 2097152 >&2; echo done-writing";
    let start = Instant::now();
    let result = tool
        .execute(json!({ "command": command, "timeout_secs": 20 }))
        .await;
    let elapsed = start.elapsed();
    let content = result.content();
    assert!(
        !result.is_error(),
        "must not time out: {}",
        content.chars().take(200).collect::<String>()
    );
    assert!(content.contains("done-writing"), "tail of stdout kept");
    assert!(
        content.contains("\ntruncated: stdout, stderr\n"),
        "both streams capped"
    );
    assert!(content.ends_with("exit_code: 0"), "exit code must be 0");
    assert!(
        elapsed < Duration::from_secs(15),
        "took {}ms",
        elapsed.as_millis()
    );
}

/// Missing `command` argument returns a structured error.
///
/// Why: Guard against malformed LLM function calls.
/// What: `execute({})` without `command`; expects error.
/// Test: This test.
#[tokio::test]
async fn missing_command_returns_error() {
    let tool = BashTool::default_config();
    let result = tool.execute(json!({})).await;
    assert!(result.is_error());
    assert!(
        result.content().contains("missing required 'command'"),
        "got: {}",
        result.content()
    );
}

/// Empty `command` string is rejected with a structured error.
///
/// Why: An empty command would spawn `sh -c ''` which silently succeeds but
/// does nothing useful; better to surface an error.
/// What: `execute({"command": "   "})` returns error.
/// Test: This test.
#[tokio::test]
async fn empty_command_returns_error() {
    let tool = BashTool::default_config();
    let result = tool.execute(json!({"command": "   "})).await;
    assert!(result.is_error());
    assert!(
        result.content().contains("must not be empty"),
        "got: {}",
        result.content()
    );
}

/// The bash tool registers in a `ToolRegistry` and is callable via `dispatch`.
///
/// Why: End-to-end guard that the registry plumbing works and the schema
/// roundtrip is correct.
/// What: Registers `BashTool`; asserts `contains("bash")` and `schemas()`
/// returns one entry; dispatches `echo ok` and checks output.
/// Test: This test.
#[tokio::test]
async fn registry_registration_and_dispatch() {
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(BashTool::default_config()));

    assert!(reg.contains("bash"), "registry must know about 'bash'");
    assert_eq!(reg.schemas().len(), 1, "exactly one schema");

    let schema_val = reg.schemas().into_iter().next().expect("schema");
    let fn_name = schema_val
        .pointer("/function/name")
        .and_then(Value::as_str)
        .expect("function.name");
    assert_eq!(fn_name, "bash");

    let result = reg
        .dispatch("bash", json!({"command": "echo registry-ok"}))
        .await;
    assert!(
        !result.is_error(),
        "dispatch must succeed: {}",
        result.content()
    );
    assert!(result.content().contains("registry-ok"));
}

/// `restricted_tiers` includes `ReadOnly` and `Analytics`.
///
/// Why: The RBAC check at `dispatch_for_user` reads `restricted_tiers()`; we
/// must guarantee the bash tool is never accessible to low-trust callers.
/// What: Constructs `BashTool` and checks the returned slice.
/// Test: This test.
#[test]
fn restricted_tiers_includes_readonly_and_analytics() {
    use crate::tools::traits::ServiceTier;
    let tool = BashTool::default_config();
    let tiers = tool.restricted_tiers();
    assert!(
        tiers.contains(&ServiceTier::ReadOnly),
        "ReadOnly must be restricted"
    );
    assert!(
        tiers.contains(&ServiceTier::Analytics),
        "Analytics must be restricted"
    );
}
