//! The child half of `tm prompt` (#9879): run one `claude -p` to its end.
//!
//! Why: `tm prompt` must behave like `claude -p` from a script, cron or CI —
//! one result on stdout, a non-zero exit on any failure, and no process left
//! behind on a timeout or a signal. Keeping the child logic apart from the
//! launch composition lets the tests drive it with a plain `sh` stand-in.
//! What: [`run_child`] spawns the prepared command in its own process group,
//! writes the prompt to its stdin, reads its stream-JSON stdout for the
//! `result` event, and kills and reaps the whole group on a timeout or on the
//! `shutdown` future. [`report`] turns the end state into an exit code and the
//! text for stdout or stderr; only a successful result reaches stdout.
//! Test: `prompt_run_tests.rs`.

use std::future::Future;
use std::os::unix::process::CommandExt as _;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::Serialize;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};

/// Exit code for a run the timeout ended (the `timeout(1)` convention).
pub(crate) const EXIT_TIMEOUT: i32 = 124;
/// Exit code for a run that failed: child error, error result or no result.
pub(crate) const EXIT_FAILED: i32 = 1;

/// How long stdout may keep draining after the child itself has exited.
const DRAIN_GRACE: Duration = Duration::from_secs(2);
/// How long the reap after SIGKILL may take before it is reported.
const REAP_BOUND: Duration = Duration::from_secs(5);
/// How much of the child's stderr is kept for a failure message.
const STDERR_TAIL_BYTES: usize = 4096;

/// The fields `tm prompt` keeps from the stream-JSON `result` event.
///
/// What: `--json` prints exactly this object.
/// Test: `json_output_has_the_documented_shape`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct PromptResult {
    /// The final assistant text.
    pub result: String,
    /// Claude Code's own error flag for the run.
    pub is_error: bool,
    /// Total cost in USD, when the event carries one.
    pub cost_usd: Option<f64>,
    /// The Claude Code session id of the run.
    pub session_id: Option<String>,
    /// Wall-clock duration Claude Code reports.
    pub duration_ms: Option<u64>,
    /// The event's `subtype` (`success`, `error_max_turns`, …); not printed.
    #[serde(skip)]
    pub subtype: String,
}

impl PromptResult {
    /// Parse one stdout line; `Some` only for a `{"type":"result",…}` event.
    ///
    /// Test: `parse_reads_a_result_event_and_skips_others`.
    pub(crate) fn parse(line: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        if v.get("type")?.as_str()? != "result" {
            return None;
        }
        Some(Self {
            result: v["result"].as_str().unwrap_or_default().to_owned(),
            is_error: v["is_error"].as_bool().unwrap_or(false),
            // Claude Code renamed `cost_usd` to `total_cost_usd`; read either.
            cost_usd: v["total_cost_usd"]
                .as_f64()
                .or_else(|| v["cost_usd"].as_f64()),
            session_id: v["session_id"].as_str().map(str::to_owned),
            duration_ms: v["duration_ms"].as_u64(),
            subtype: v["subtype"].as_str().unwrap_or_default().to_owned(),
        })
    }
}

/// How one run ended.
#[derive(Debug)]
pub(crate) enum RunEnd {
    /// The child exited by itself.
    Exited {
        /// Its exit status.
        status: ExitStatus,
        /// The last `result` event it printed, if any.
        result: Option<PromptResult>,
        /// The tail of its stderr.
        stderr_tail: String,
    },
    /// The timeout fired; the group was killed and reaped. Carries the
    /// session id the `system/init` event named, if one arrived (#9879).
    TimedOut(Duration, Option<String>),
    /// `shutdown` resolved with this signal number; the group was killed and
    /// reaped. Carries the `system/init` session id, as for `TimedOut`.
    Signalled(i32, Option<String>),
}

impl RunEnd {
    /// The session id of a run tm killed, so its record can be ended (#9879).
    ///
    /// What: the `system/init` session id of a `TimedOut` or `Signalled`
    /// end; `None` for a child that exited by itself, whose own `SessionEnd`
    /// hook ran, or when no init event arrived.
    /// Test: `the_init_session_id_rides_on_a_killed_end`.
    pub(crate) fn killed_session_id(&self) -> Option<&str> {
        match self {
            Self::TimedOut(_, id) | Self::Signalled(_, id) => id.as_deref(),
            Self::Exited { .. } => None,
        }
    }
}

/// The session id of a stream-JSON `{"type":"system","subtype":"init",…}`
/// line; `None` for any other line.
///
/// Test: `the_init_session_id_rides_on_a_killed_end`.
fn init_session_id(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    if v.get("type")?.as_str()? != "system" || v.get("subtype")?.as_str()? != "init" {
        return None;
    }
    v.get("session_id")?.as_str().map(str::to_owned)
}

/// What `tm prompt` prints and exits with.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Report {
    /// The process exit code.
    pub code: i32,
    /// Text for stdout; `Some` only on success.
    pub stdout: Option<String>,
    /// Text for stderr; `Some` on every failure.
    pub stderr: Option<String>,
}

/// Run `cmd` with `prompt` on its stdin until it ends, `timeout` passes or
/// `shutdown` resolves.
///
/// Why: a headless run must never leave its `claude`, or anything that
/// `claude` started, alive after `tm prompt` returns.
/// What: puts the child in a new process group, pipes all three streams,
/// writes `prompt` then closes stdin, and keeps the last `result` event from
/// stdout. After the child exits, stdout drains for at most [`DRAIN_GRACE`].
/// On every path the group is sent SIGKILL at the end (a no-op when it is
/// empty) and a killed child is reaped within [`REAP_BOUND`].
///
/// # Errors
///
/// The spawn fails, or a killed child cannot be reaped in time.
///
/// Test: `a_success_result_is_read_from_stream_json`,
/// `a_hung_child_is_killed_and_reaped_on_timeout`,
/// `a_signal_kills_and_reaps_the_child`, `the_prompt_reaches_the_child_stdin`.
pub(crate) async fn run_child(
    mut cmd: std::process::Command,
    prompt: &str,
    timeout: Duration,
    shutdown: impl Future<Output = i32>,
) -> Result<RunEnd> {
    // #9879: its own group, so a timeout reaches every descendant, and a
    // terminal Ctrl-C reaches only tm, which then ends the group.
    cmd.process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .context("could not start claude")?;
    let pgid = child
        .id()
        .context("claude exited before its pid was read")?;
    let mut stdin = child.stdin.take().context("claude stdin was not piped")?;
    let stdout = child.stdout.take().context("claude stdout was not piped")?;
    let stderr = child.stderr.take().context("claude stderr was not piped")?;

    let prompt_bytes = prompt.as_bytes().to_vec();
    // A child that exits without reading its stdin is reported by its exit.
    tokio::spawn(async move {
        let _ = stdin.write_all(&prompt_bytes).await;
        let _ = stdin.shutdown().await;
    });
    let stderr_task = tokio::spawn(read_tail(stderr));

    let mut lines = BufReader::new(stdout).lines();
    let mut result = None;
    // #9879: the init event's id, so a killed run's record can be ended.
    let mut session = None;
    let outcome = {
        let drive = drive(&mut child, &mut lines, &mut result, &mut session);
        tokio::pin!(drive);
        let shutdown = shutdown;
        tokio::pin!(shutdown);
        tokio::select! {
            // #9879: a failed reap is kept until the group is killed below.
            status = &mut drive => Ok(status),
            // `None` is the timeout, `Some(sig)` a signal; the end is built
            // below, once `drive` no longer holds `session`.
            () = tokio::time::sleep(timeout) => Err(None),
            sig = &mut shutdown => Err(Some(sig)),
        }
    };
    let outcome = outcome.map_err(|cut| match cut {
        None => RunEnd::TimedOut(timeout, session.clone()),
        Some(sig) => RunEnd::Signalled(sig, session.clone()),
    });
    kill_group(pgid);
    match outcome {
        Ok(status) => {
            let status = status?;
            // A descendant outside the group may hold stderr; wait briefly.
            let stderr_tail = match tokio::time::timeout(DRAIN_GRACE, stderr_task).await {
                Ok(Ok(tail)) => tail,
                _ => String::new(),
            };
            Ok(RunEnd::Exited {
                status,
                result,
                stderr_tail,
            })
        }
        Err(end) => {
            tokio::time::timeout(REAP_BOUND, child.wait())
                .await
                .context("claude did not exit after SIGKILL")?
                .context("could not reap claude")?;
            stderr_task.abort();
            Ok(end)
        }
    }
}

/// Read stdout lines until EOF or the child exits, keeping `result` events.
async fn drive(
    child: &mut tokio::process::Child,
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    result: &mut Option<PromptResult>,
    session: &mut Option<String>,
) -> Result<ExitStatus> {
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(line)) => {
                    if session.is_none() {
                        *session = init_session_id(&line);
                    }
                    keep_result(&line, result);
                }
                // EOF or an unreadable stream: the exit status decides.
                _ => return child.wait().await.context("could not reap claude"),
            },
            status = child.wait() => {
                let status = status.context("could not reap claude")?;
                // A descendant may hold stdout open; drain briefly, no longer.
                let _ = tokio::time::timeout(DRAIN_GRACE, async {
                    while let Ok(Some(line)) = lines.next_line().await {
                        keep_result(&line, result);
                    }
                })
                .await;
                return Ok(status);
            }
        }
    }
}

fn keep_result(line: &str, result: &mut Option<PromptResult>) {
    if let Some(parsed) = PromptResult::parse(line) {
        *result = Some(parsed);
    }
}

/// SIGKILL every process left in group `pgid`; an empty group is not an error.
fn kill_group(pgid: u32) {
    let Ok(raw) = i32::try_from(pgid) else { return };
    let _ = nix::sys::signal::killpg(
        nix::unistd::Pid::from_raw(raw),
        nix::sys::signal::Signal::SIGKILL,
    );
}

/// Keep the last [`STDERR_TAIL_BYTES`] of `stream`.
async fn read_tail(mut stream: tokio::process::ChildStderr) -> String {
    let mut tail = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = stream.read(&mut buf).await {
        if n == 0 {
            break;
        }
        tail.extend_from_slice(&buf[..n]);
        if tail.len() > STDERR_TAIL_BYTES {
            tail.drain(..tail.len() - STDERR_TAIL_BYTES);
        }
    }
    String::from_utf8_lossy(&tail).trim().to_owned()
}

/// Decide the exit code and output for `end`.
///
/// Why: the Fail-Open Check — a run that did not end in a successful result
/// must never print a result or exit 0.
/// What: success needs an exit status of 0, a `result` event, `is_error`
/// false and subtype `success`; then stdout carries the text, or with `json`
/// the [`PromptResult`] object. Every other end prints nothing on stdout and
/// a reason on stderr, with [`EXIT_TIMEOUT`] for a timeout, `128 + signal`
/// for a signal and [`EXIT_FAILED`] otherwise.
/// Test: `report_success_prints_the_result_only`,
/// `report_never_prints_a_result_on_failure`,
/// `json_output_has_the_documented_shape`.
pub(crate) fn report(end: &RunEnd, json: bool) -> Report {
    let fail = |code: i32, reason: String| Report {
        code,
        stdout: None,
        stderr: Some(format!("tm prompt: {reason}")),
    };
    match end {
        RunEnd::TimedOut(after, _) => fail(
            EXIT_TIMEOUT,
            format!("timed out after {}s; claude was killed", after.as_secs()),
        ),
        RunEnd::Signalled(sig, _) => fail(
            128 + sig,
            format!("interrupted by signal {sig}; claude was killed"),
        ),
        RunEnd::Exited {
            status,
            result,
            stderr_tail,
        } => {
            let detail = if stderr_tail.is_empty() {
                String::new()
            } else {
                format!("\nclaude stderr:\n{stderr_tail}")
            };
            match result {
                Some(r) if status.success() && !r.is_error && r.subtype == "success" => {
                    let text = if json {
                        serde_json::to_string(r).unwrap_or_default()
                    } else {
                        r.result.clone()
                    };
                    Report {
                        code: 0,
                        stdout: Some(text),
                        stderr: None,
                    }
                }
                Some(r) => fail(
                    EXIT_FAILED,
                    format!(
                        "claude reported an error ({}, {status}): {}{detail}",
                        if r.subtype.is_empty() {
                            "no subtype"
                        } else {
                            &r.subtype
                        },
                        r.result
                    ),
                ),
                None => fail(
                    EXIT_FAILED,
                    format!("claude ended ({status}) without a result event{detail}"),
                ),
            }
        }
    }
}

#[cfg(test)]
#[path = "prompt_run_tests.rs"]
mod tests;
