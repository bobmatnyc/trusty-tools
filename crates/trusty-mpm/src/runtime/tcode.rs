//! trusty-code (`tcode`) runtime adapter.
//!
//! Why: alongside the OAuth-based Claude Code runtime, operators need a
//! lightweight, API-key-based backend for cost-sensitive deployments. `tcode`
//! (the trusty-code CLI) talks directly to the Anthropic API using the
//! `ANTHROPIC_API_KEY` from the environment — the opposite of `ClaudeCodeAdapter`,
//! which *scrubs* that key so Claude Code falls back to OAuth.
//! What: [`TcodeAdapter`] wraps a [`ManagedTmuxDriver`] and implements
//! [`RuntimeAdapter`]; `spawn` builds a `tcode run-task` command rooted at the
//! workspace and sends it to the named tmux pane after verifying the `tcode`
//! binary is on PATH. The `ANTHROPIC_API_KEY` is intentionally preserved.
//! Test: `tcode_adapter_identifies`, `tcode_build_spawn_command_*`,
//! `tcode_adapter_spawn_sends_run_task` (see the module test block).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tracing::{debug, warn};

use crate::core::bounded_proc::run_bounded;
use crate::session_manager::ManagedTmuxDriver;

use super::RuntimeAdapter;
use super::RuntimeError;

/// The `tcode` binary name expected on PATH.
///
/// Why: centralises the binary name so the availability check and the spawn
/// command never drift apart.
/// What: literal `"tcode"` — the binary produced by the `trusty-code` crate
/// (`[[bin]] name = "tcode"`).
/// Test: `tcode_build_spawn_command_starts_with_binary`.
const TCODE_BINARY: &str = "tcode";

/// Default agent name `tcode run-task` is invoked with when the operator does
/// not pin one.
///
/// Why: `tcode run-task <agent> <task> --project <cwd>` requires an agent name;
/// `engineer` is the general-purpose implementation agent shipped in every
/// `.claude/agents/` directory, making it the safe, predictable default for a
/// freshly provisioned managed session.
/// What: literal `"engineer"`.
/// Test: `tcode_build_spawn_command_uses_default_agent`.
const DEFAULT_AGENT: &str = "engineer";

/// What the `tcode-micro` runtime appends to the `tcode` launch line (#13775).
const MICRO_MODE_FLAG: &str = " --mode micro";

/// The marker a `tcode-micro` launch line prints when `tcode` exits (#13808):
/// `tm-micro-exit:<status>:<unix seconds>`, read by
/// `daemon::managed_routes::launch_verify`.
pub(crate) const MICRO_EXIT_PREFIX: &str = "tm-micro-exit:";

/// How long `tcode run-task --help` may take before a micro launch is refused.
const HELP_BUDGET: Duration = Duration::from_secs(10);

/// Runtime adapter that launches the `tcode` CLI inside a tmux session.
///
/// Why: provides the direct-Anthropic-API alternative to `ClaudeCodeAdapter`;
/// coupling the launch sequence (binary check, command construction, tmux send)
/// to a typed adapter keeps the session manager free of runtime-specific logic.
/// What: holds a [`ManagedTmuxDriver`] reference; `spawn` verifies the `tcode`
/// binary exists, builds a `tcode run-task <agent> <task> --project <cwd>`
/// command, and sends it to the named pane. Unlike the Claude Code adapter it
/// does NOT scrub `ANTHROPIC_API_KEY` — `tcode` needs it for the API-key path.
/// Test: `tcode_adapter_identifies`, `tcode_adapter_spawn_sends_run_task`.
pub struct TcodeAdapter {
    tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>,
    /// #13775: the `tcode` to launch in micro mode; `None` is the normal launch.
    micro: Option<PathBuf>,
    /// #13775: the micro-mode probe's verdict, when it ran before `spawn`.
    probed: Option<Result<(), String>>,
}

impl TcodeAdapter {
    /// Construct an adapter backed by the given tmux driver.
    ///
    /// Why: the session manager injects the tmux driver via `Arc<dyn …>` so the
    /// adapter is testable without a real tmux binary.
    /// What: stores the driver reference.
    /// Test: used in every `TcodeAdapter` test.
    pub fn new(tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>) -> Self {
        Self {
            tmux,
            micro: None,
            probed: None,
        }
    }

    /// The `tcode-micro` runtime: the same launch with `--mode micro` (#13775).
    ///
    /// Why: it names `tcode` by path, so that the binary that was probed is the
    /// one that runs, whatever PATH the pane has.
    /// Test: `only_the_micro_runtime_appends_the_mode_flag`.
    pub fn new_micro(tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>) -> Self {
        Self {
            tmux,
            micro: Some(micro_binary()),
            probed: None,
        }
    }

    /// [`Self::new_micro`] with the micro-mode probe already run (#13775).
    ///
    /// Why: the probe waits up to [`HELP_BUDGET`] on a child process, and the
    /// daemon launches from async routes through the sync `spawn`.
    /// What: see [`Self::micro_probed_at`].
    /// Test: `the_micro_probe_runs_off_the_async_worker`.
    pub async fn new_micro_probed(tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>) -> Self {
        Self::micro_probed_at(tmux, micro_binary()).await
    }

    /// A micro adapter for `binary` whose probe ran on tokio's blocking pool.
    ///
    /// What: stores the verdict, so `spawn` sends or refuses without probing.
    /// A probe task that panics or is cancelled is a refusal.
    /// Test: `the_micro_probe_runs_off_the_async_worker`.
    async fn micro_probed_at(
        tmux: Arc<dyn ManagedTmuxDriver + Send + Sync>,
        binary: PathBuf,
    ) -> Self {
        let probe = binary.clone();
        let verdict = tokio::task::spawn_blocking(move || micro_mode_verdict(&probe, HELP_BUDGET))
            .await
            .unwrap_or_else(|e| {
                Err(format!(
                    "tcode-micro refused: the micro-mode probe did not finish: {e}"
                ))
            });
        Self {
            tmux,
            micro: Some(binary),
            probed: Some(verdict),
        }
    }

    /// Return `true` if the `tcode` binary can be found on `PATH`.
    ///
    /// Why: `spawn` must return `RuntimeError::BinaryNotFound` rather than
    /// sending a command that silently fails inside the pane. The previous
    /// implementation shelled out to `which`, which is absent on some targets
    /// (notably Windows) and adds a subprocess; the `which` crate performs the
    /// same PATH/PATHEXT resolution portably and in-process (#1213).
    /// What: resolves `tcode` against `PATH` via [`which::which`] and reports
    /// whether a matching executable was found (any lookup error → `false`).
    /// Test: `tcode_adapter_binary_check_returns_bool`.
    fn tcode_available() -> bool {
        which::which(TCODE_BINARY).is_ok()
    }

    /// Build the `tcode run-task` line and send it to the named tmux pane.
    ///
    /// Why: this is the half of `spawn` AFTER the binary-availability gate —
    /// command construction plus the tmux send. Factoring it out lets the unit
    /// tests exercise the send path deterministically through `FakeTmux` without
    /// a real `tcode` binary on PATH (the availability check is the only part
    /// that depends on the environment), closing the silent-skip gap in #1213.
    /// What: constructs the command via [`build_spawn_command`] (which carries
    /// the `TM_MANAGED_SESSION_ID` export, #2023 component B), logs it, and
    /// forwards it to
    /// [`send_command_line`](crate::session_manager::ManagedTmuxDriver::send_command_line),
    /// mapping any tmux failure to [`RuntimeError::TmuxUnavailable`]. It does
    /// NOT check binary availability.
    ///
    /// #8233 review (HIGH): this used the UNGUARDED `send_line`, and the line's
    /// length is dominated by the free-form `task`, so a task over ~960 bytes
    /// reproduced the original defect here — the tty's canonical-mode buffer
    /// dropped the tail in the kernel and `tcode` ran a silently TRUNCATED task.
    /// The guard turns that into a refusal the caller marks the record errored
    /// on. `tcode run-task` takes its task as an argv token with no file form to
    /// redirect it through, so refusing is the whole remedy available inside this
    /// crate; the alternative — running a task nobody wrote — is worse than not
    /// running one.
    /// Test: `tcode_adapter_spawn_sends_run_task` (always runs in CI),
    /// `tcode_spawn_refuses_a_task_that_would_truncate`.
    fn send_spawn_command(
        &self,
        tmux_name: &str,
        cwd: &Path,
        task: &str,
        session_id: &str,
    ) -> Result<(), RuntimeError> {
        let command = match &self.micro {
            // #13833: the line also reports how `tcode` ended to the store.
            None => with_finish_report(
                &build_spawn_command(cwd, task, session_id),
                self.exit_status_word(tmux_name),
            )?,
            Some(binary) => {
                // #13775: a verdict from `micro_probed_at` replaces the probe.
                match &self.probed {
                    Some(verdict) => verdict.clone().map_err(RuntimeError::Spawn)?,
                    None => require_micro_mode(binary, HELP_BUDGET)?,
                }
                let binary = shell_single_quote(&binary.to_string_lossy());
                let line = launch_line(&binary, cwd, task, session_id) + MICRO_MODE_FLAG;
                // #13808: the exit marker tells a failed launch from a finished run.
                let marker = micro_exit_marker(self.exit_status_word(tmux_name));
                // #13833: the finish report goes first, bound to `tcode`'s status.
                micro_finish_tail(&line, &finish_report_bin()?) + &marker
            }
        };
        debug!(
            session = %tmux_name,
            cwd = %cwd.display(),
            task = %task,
            "spawning tcode in tmux pane"
        );
        self.tmux
            .send_command_line(tmux_name, None, &command)
            .map_err(|e| RuntimeError::TmuxUnavailable(e.to_string()))?;
        // #2157 item 1: durable publish, belt-and-suspenders alongside the
        // pane-shell export baked into build_spawn_command above — see
        // `claude_code::ClaudeCodeAdapter::publish_session_env` for the full
        // rationale (shared verbatim here). Best-effort; never fails the spawn.
        if let Err(e) = self
            .tmux
            .set_environment(tmux_name, "TM_MANAGED_SESSION_ID", session_id)
        {
            debug!(
                session = %tmux_name,
                "tmux set-environment TM_MANAGED_SESSION_ID failed (non-fatal): {e}"
            );
        }
        Ok(())
    }

    /// The pane shell's word for the last exit status (#13808).
    ///
    /// Why: fish refuses `$?`, and with it the whole launch line, so a fish
    /// pane would never start `tcode` at all.
    /// What: `$status` when the pane's foreground command reads `fish`, else
    /// POSIX `"$?"` (sh, bash, zsh; also when the pane cannot be read).
    /// #13833: an unreadable pane is logged, because if it runs fish the
    /// launch line is refused there and `tcode` does not start.
    /// Test: `only_the_micro_runtime_appends_the_mode_flag` (the POSIX word),
    /// `a_fish_pane_is_sent_no_posix_status_word`.
    fn exit_status_word(&self, tmux_name: &str) -> &'static str {
        let shell = self
            .tmux
            .get_pane_id(tmux_name)
            .and_then(|pane| self.tmux.pane_foreground_command(&pane).ok());
        match shell {
            Some(cmd) if cmd.trim().trim_start_matches('-') == "fish" => "$status",
            Some(_) => "\"$?\"",
            None => {
                // #13833: visible, not silent; see the doc above.
                warn!(session = %tmux_name, "pane shell unreadable; sending a POSIX launch line");
                "\"$?\""
            }
        }
    }
}

/// Build the shell line sent to the tmux pane to start `tcode` for `task` at `cwd`.
///
/// Why: command construction is the single most regression-prone part of the
/// adapter (quoting, project flag, agent selection), so it is factored into a
/// pure function that can be unit-tested without spawning a process or tmux.
/// An `export TM_MANAGED_SESSION_ID='<session_id>'; ` prefix (#2023 component B)
/// is prepended so a command run in the pane's shell after `tcode` exits can
/// identify the managed session — `tmux set-environment` alone does not reach
/// the pane's already-running login shell, so the export must be part of the
/// literal command line sent via `send_line` (see `claude_code::
/// session_id_export_prefix` for the full rationale, shared verbatim here).
/// What: returns `export TM_MANAGED_SESSION_ID='<id>'; tcode run-task
/// <DEFAULT_AGENT> '<task>' --project '<cwd>'`, single-quoting the session id,
/// task, and project path so spaces and shell metacharacters in any of them are
/// passed literally. Embedded single quotes are escaped using the POSIX `'\''`
/// idiom. The `ANTHROPIC_API_KEY` is deliberately NOT scrubbed — `tcode` uses
/// it for the direct-API path.
/// Test: `tcode_build_spawn_command_*` in the module test block.
fn build_spawn_command(cwd: &Path, task: &str, session_id: &str) -> String {
    launch_line(TCODE_BINARY, cwd, task, session_id)
}

/// The `tcode` a micro launch names: the one on PATH, else the bare name.
fn micro_binary() -> PathBuf {
    which::which(TCODE_BINARY).unwrap_or_else(|_| TCODE_BINARY.into())
}

/// Refuse a `tcode` whose `run-task --help` does not list `micro` (#13775).
///
/// Why: a `tcode` without micro mode runs its normal mode on `--mode micro`
/// and reports no error.
/// What: [`micro_mode_verdict`] as a [`RuntimeError::Spawn`].
/// Test: `a_tcode_without_micro_mode_is_never_launched`.
fn require_micro_mode(binary: &Path, budget: Duration) -> Result<(), RuntimeError> {
    micro_mode_verdict(binary, budget).map_err(RuntimeError::Spawn)
}

/// `Ok` when `binary run-task --help` lists `micro`, else the refusal text.
///
/// What: `--help` ends before any daemon or model call. A probe that cannot
/// run, fails or outlives `budget` is a refusal too. It blocks for up to
/// `budget`.
/// Test: `a_tcode_without_micro_mode_is_never_launched`.
fn micro_mode_verdict(binary: &Path, budget: Duration) -> Result<(), String> {
    let mut help = Command::new(binary);
    help.args(["run-task", "--help"]).stdin(Stdio::null());
    let why = match run_bounded(help, budget) {
        Ok(out) if !out.status.success() => format!("failed ({})", out.status),
        Ok(out) => {
            let mut words = out.stdout.split(|c: char| !c.is_alphanumeric());
            if words.any(|word| word == "micro") {
                return Ok(());
            }
            "does not list micro mode".to_string()
        }
        Err(e) => e.to_string(),
    };
    Err(format!(
        "tcode-micro refused: `{} run-task --help` {why}; install a tcode with micro mode",
        binary.display()
    ))
}

/// What a `tcode-micro` launch line ends with (#13808).
///
/// Why: a micro run that fails at once and one that finished both leave a
/// bare shell, which the runtime reaper reads as `Stopped`; only the exit
/// status tells them apart, and only the pane's shell has it.
/// What: `; printf '<MICRO_EXIT_PREFIX>%s:' <status>; date +%s`, which prints
/// one `tm-micro-exit:<status>:<unix seconds>` line. `date` is an external
/// command, so only `status` (see `TcodeAdapter::exit_status_word`) depends on
/// the shell.
/// Test: `only_the_micro_runtime_appends_the_mode_flag`.
fn micro_exit_marker(status: &str) -> String {
    format!("; printf '{MICRO_EXIT_PREFIX}%s:' {status}; date +%s")
}

/// The launch line of [`build_spawn_command`], with `binary` as a shell word.
fn launch_line(binary: &str, cwd: &Path, task: &str, session_id: &str) -> String {
    format!(
        "export TM_MANAGED_SESSION_ID={}; {binary} run-task {DEFAULT_AGENT} {} --project {}",
        shell_single_quote(session_id),
        shell_single_quote(task),
        shell_single_quote(&cwd.to_string_lossy()),
    )
}

/// Wrap `value` in single quotes, escaping any embedded single quotes.
///
/// Why: the task description and workspace path are operator/agent-supplied and
/// may contain spaces or shell metacharacters; single-quoting prevents the tmux
/// pane shell from word-splitting or interpreting them.
/// What: returns `'value'` with each embedded `'` replaced by the POSIX-safe
/// sequence `'\''` (close-quote, escaped-quote, re-open-quote).
/// Test: `tcode_shell_quote_escapes_embedded_quote`.
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Append the finish report to a `tcode` launch line (#13833).
///
/// Why: an ended one-shot run reads as a stopped session, and only the pane
/// shell sees how `tcode` exited, so the line itself must tell the store.
/// What: resolves this `tm` binary's own path, so the verb runs whatever PATH
/// the pane has, and appends [`finish_tail`]. `status` is the pane shell's
/// word for the last exit status. A binary path that cannot be read refuses
/// the launch, as the Claude Code launch does (#8233).
/// Test: `tcode_adapter_spawn_sends_run_task`,
/// `the_launch_line_reports_the_finish_within_the_line_limit`.
fn with_finish_report(line: &str, status: &str) -> Result<String, RuntimeError> {
    let tm = finish_report_bin()?;
    Ok(finish_tail(line, &tm, status))
}

/// `<line>; '<tm>' __run-finished <status>` (#13833).
///
/// Why: a run that ended by itself in error must be recorded too, so the verb
/// gets the status and decides
/// ([`crate::session_manager::run_finished::run_end_cause`]).
/// What: `status` comes from `TcodeAdapter::exit_status_word`, because fish
/// rejects `$?` at parse time and drops the whole line. The tail costs
/// `20 + len(<status>) + len(<tm>)` bytes of the line's
/// [`crate::core::tmux::MAX_PANE_COMMAND_BYTES`] budget, plus 3 bytes for
/// each `'` in the path, which [`shell_single_quote`] writes as `'\''`.
/// Test: `a_plain_launch_line_reports_every_exit_status_of_tcode`,
/// `the_launch_line_reports_the_finish_within_the_line_limit`.
fn finish_tail(line: &str, tm: &str, status: &str) -> String {
    format!(
        "{line}; {} {} {status}",
        shell_single_quote(tm),
        crate::session_manager::run_finished::RUN_FINISHED_VERB
    )
}

/// This `tm` binary's own path, or the refusal of the launch (#13833).
fn finish_report_bin() -> Result<String, RuntimeError> {
    crate::core::spawn_disclaim::launch_wrapper_bin().ok_or_else(|| {
        RuntimeError::Spawn(
            "could not resolve this `tm` binary's own path, so a finished tcode run could \
             not be recorded (#13833)"
                .to_owned(),
        )
    })
}

/// The finish report of a `tcode-micro` line, which [`micro_exit_marker`]
/// follows (#13833, #13808).
///
/// Why: the marker prints the status of what precedes it, so the report must
/// run only after a clean `tcode` exit and must never change that status: a
/// store write that failed would else read as a failed micro launch.
/// What: `<line> && sh -c '"$0" __run-finished 0; exit 0' '<tm>'`. The status
/// is `tcode`'s own in every case, and sh, bash, zsh and fish 3+ parse it.
/// Test: `the_micro_marker_reports_the_status_of_tcode_not_of_the_finish_report`.
fn micro_finish_tail(line: &str, tm: &str) -> String {
    format!(
        "{line} && sh -c '\"$0\" {} 0; exit 0' {}",
        crate::session_manager::run_finished::RUN_FINISHED_VERB,
        shell_single_quote(tm)
    )
}

impl RuntimeAdapter for TcodeAdapter {
    /// Launch `tcode` in the named tmux session.
    ///
    /// Why: the session manager calls this after creating the tmux pane so the
    /// `tcode` agent process starts inside it, rooted at the workspace.
    /// What: checks that `tcode` is on PATH (returns `BinaryNotFound` if not),
    /// builds the `tcode run-task` command via [`build_spawn_command`], and
    /// sends it to the pane. `ANTHROPIC_API_KEY` is preserved (API-key path).
    /// `session_id` (the managed session UUID, #2023 component B) is exported
    /// into the pane shell so it survives `tcode` exiting. `gh_env` (#3025)
    /// is currently UNUSED by this adapter — `tcode` sessions are out of
    /// scope for the `GH_TOKEN` spawn-env injection (the issue is scoped to
    /// Claude Code's Bash-tool `gh` calls); accepted only to satisfy the
    /// shared [`RuntimeAdapter`] signature.
    /// Test: `tcode_adapter_spawn_sends_run_task`.
    fn spawn(
        &self,
        tmux_name: &str,
        cwd: &Path,
        task: &str,
        session_id: &str,
        gh_env: &[(String, String)],
    ) -> Result<(), RuntimeError> {
        let _ = gh_env;
        if !Self::tcode_available() {
            return Err(RuntimeError::BinaryNotFound(
                "tcode binary not found on PATH — install trusty-code first".into(),
            ));
        }
        self.send_spawn_command(tmux_name, cwd, task, session_id)
    }

    /// Return `"tcode"`, or `"tcode-micro"` in micro mode.
    ///
    /// Why: logs and status responses must identify this adapter by name so
    /// operators can distinguish it from the `claude-code` runtime.
    /// What: static string, no I/O.
    /// Test: `tcode_adapter_identifies`.
    fn identify(&self) -> &str {
        self.micro.as_ref().map_or("tcode", |_| "tcode-micro")
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_helpers::FakeTmux;
    use super::*;

    /// Fixed managed-session UUID string reused across command-builder tests
    /// (#2023 component B) — a representative id, not a real session.
    const TEST_SESSION_ID: &str = "11111111-2222-3333-4444-555555555555";

    #[test]
    fn tcode_adapter_identifies() {
        let fake = FakeTmux::new();
        let adapter = TcodeAdapter::new(fake);
        assert_eq!(adapter.identify(), "tcode");
    }

    /// A `tcode` stand-in that runs `body` when `run-task --help` is called.
    fn fake_tcode(dir: &tempfile::TempDir, body: &str) -> PathBuf {
        let path = dir.path().join("tcode");
        let script = format!("#!/bin/sh\n[ \"$*\" = 'run-task --help' ] || exit 9\n{body}\n");
        trusty_common::exec_stub::write_executable(&path, script).expect("stub");
        path
    }

    fn micro_adapter(tmux: &Arc<FakeTmux>, binary: PathBuf) -> TcodeAdapter {
        let (tmux, micro) = (tmux.clone(), Some(binary));
        TcodeAdapter {
            tmux,
            micro,
            probed: None,
        }
    }

    /// #13775: literal launch lines, so neither runtime's can drift.
    #[test]
    fn only_the_micro_runtime_appends_the_mode_flag() {
        let dir = tempfile::tempdir().expect("tempdir");
        let binary = fake_tcode(&dir, "echo '`daily-driver`, `parity` or `micro`.'");
        let (cwd, fake) = (Path::new("/tmp/ws"), FakeTmux::new());
        for adapter in [
            TcodeAdapter::new(fake.clone()),
            micro_adapter(&fake, binary.clone()),
        ] {
            adapter
                .send_spawn_command("t", cwd, "some task", TEST_SESSION_ID)
                .expect("launch");
        }
        let line = |binary: &str| {
            format!(
                "export TM_MANAGED_SESSION_ID='{TEST_SESSION_ID}'; \
                 {binary} run-task engineer 'some task' --project '/tmp/ws'"
            )
        };
        let sends = fake.sends.lock().expect("send log mutex");
        // #13833: both lines report how the run ended.
        let finish = |line: String| with_finish_report(&line, "\"$?\"").expect("tm path");
        assert_eq!(sends[0].1, finish(line("tcode")));
        // #13808: the micro line ends with its POSIX exit marker.
        let tm = shell_single_quote(&finish_report_bin().expect("tm path"));
        let micro = line(&format!("'{}'", binary.display()))
            + &format!(" --mode micro && sh -c '\"$0\" __run-finished 0; exit 0' {tm}")
            + "; printf 'tm-micro-exit:%s:' \"$?\"; date +%s";
        assert_eq!(sends[1].1, micro);
        // The managed identity is published the same way for both.
        let env_sets = fake.env_sets.lock().expect("env-set log mutex");
        assert_eq!(env_sets.len(), 2);
        assert_eq!(env_sets[0], env_sets[1]);
    }

    /// #13775: no micro mode, a failed probe and no binary are all refusals.
    #[test]
    fn a_tcode_without_micro_mode_is_never_launched() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = FakeTmux::new();
        for (body, why) in [
            ("echo '`daily-driver` or `parity`'", "does not list micro"),
            ("echo micro; exit 2", "failed"),
        ] {
            let err = micro_adapter(&fake, fake_tcode(&dir, body))
                .send_spawn_command("t", dir.path(), "task", TEST_SESSION_ID)
                .expect_err("must refuse")
                .to_string();
            assert!(err.contains(why), "{err}");
            assert!(err.contains("install a tcode with micro mode"), "{err}");
        }
        let missing = dir.path().join("absent");
        assert!(require_micro_mode(&missing, HELP_BUDGET).is_err());
        let hung = fake_tcode(&dir, "echo micro; exec sleep 30");
        assert!(require_micro_mode(&hung, Duration::from_millis(200)).is_err());
        assert!(fake.sends.lock().expect("send log mutex").is_empty());
    }

    /// #13775: the probe runs on the blocking pool, so this single-threaded
    /// runtime keeps ticking through a slow `--help`; the send that follows does
    /// not probe again, and a refusal found there still sends nothing.
    #[tokio::test]
    async fn the_micro_probe_runs_off_the_async_worker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fake = FakeTmux::new();
        let binary = fake_tcode(&dir, "sleep 1; echo micro");
        let ticks = std::sync::atomic::AtomicUsize::new(0);
        let ticker = async {
            loop {
                tokio::time::sleep(Duration::from_millis(20)).await;
                ticks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let adapter = tokio::select! {
            adapter = TcodeAdapter::micro_probed_at(fake.clone(), binary) => adapter,
            _ = ticker => unreachable!("the ticker never ends"),
        };
        let ticked = ticks.load(std::sync::atomic::Ordering::Relaxed);
        assert!(ticked >= 10, "the worker was blocked: {ticked} ticks");

        let started = std::time::Instant::now();
        adapter
            .send_spawn_command("t", dir.path(), "task", TEST_SESSION_ID)
            .expect("launch");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "probed again"
        );
        let sent = fake.sends.lock().expect("send log")[0].1.clone();
        assert!(sent.contains(" --mode micro && sh -c "), "{sent}");
        assert!(sent.contains("; printf 'tm-micro-exit:"), "{sent}");

        let old = fake_tcode(&dir, "echo '`daily-driver` or `parity`'");
        let err = TcodeAdapter::micro_probed_at(fake.clone(), old)
            .await
            .send_spawn_command("t", dir.path(), "task", TEST_SESSION_ID)
            .expect_err("must refuse")
            .to_string();
        assert!(err.contains("does not list micro"), "{err}");
        assert_eq!(fake.sends.lock().expect("send log").len(), 1);
    }

    #[test]
    fn tcode_build_spawn_command_starts_with_binary() {
        let cmd = build_spawn_command(Path::new("/tmp/ws"), "do a thing", TEST_SESSION_ID);
        assert!(
            cmd.contains("tcode run-task "),
            "command must invoke the tcode binary: {cmd}"
        );
    }

    #[test]
    fn tcode_build_spawn_command_exports_managed_session_id() {
        // #2023 component B: same mechanism as the claude adapter — the export
        // must precede the tcode invocation so the pane shell retains the id
        // after tcode exits.
        let cmd = build_spawn_command(Path::new("/tmp/ws"), "do a thing", TEST_SESSION_ID);
        let expected_prefix = format!("export TM_MANAGED_SESSION_ID='{TEST_SESSION_ID}'; ");
        assert!(
            cmd.starts_with(&expected_prefix),
            "spawn command must start with the session-id export: {cmd}"
        );
        assert!(
            cmd.find("export TM_MANAGED_SESSION_ID").unwrap() < cmd.find("tcode run-task").unwrap(),
            "export must precede the tcode invocation: {cmd}"
        );
    }

    #[test]
    fn tcode_build_spawn_command_uses_default_agent() {
        let cmd = build_spawn_command(Path::new("/tmp/ws"), "do a thing", TEST_SESSION_ID);
        assert!(
            cmd.contains(&format!("run-task {DEFAULT_AGENT} ")),
            "command must target the default agent: {cmd}"
        );
    }

    #[test]
    fn tcode_build_spawn_command_includes_project_and_task() {
        let cmd = build_spawn_command(Path::new("/work/space dir"), "fix bug #12", TEST_SESSION_ID);
        assert!(
            cmd.contains("--project '/work/space dir'"),
            "command must root tcode at the (quoted) workspace cwd: {cmd}"
        );
        assert!(
            cmd.contains("'fix bug #12'"),
            "command must carry the (quoted) task description: {cmd}"
        );
    }

    #[test]
    fn tcode_build_spawn_command_does_not_scrub_api_key() {
        // The API-key path REQUIRES the key in the child env; the tcode adapter
        // must NOT prepend `env -u ANTHROPIC_API_KEY` like the claude adapter does.
        let cmd = build_spawn_command(Path::new("/tmp/ws"), "task", TEST_SESSION_ID);
        assert!(
            !cmd.contains("ANTHROPIC_API_KEY"),
            "tcode adapter must preserve ANTHROPIC_API_KEY (no env scrub): {cmd}"
        );
        assert!(
            !cmd.contains("env -u"),
            "tcode adapter must not scrub the environment: {cmd}"
        );
    }

    #[test]
    fn tcode_shell_quote_escapes_embedded_quote() {
        // A task containing a single quote must remain a single shell token.
        let quoted = shell_single_quote("it's broken");
        assert_eq!(quoted, "'it'\\''s broken'");
    }

    #[test]
    fn tcode_adapter_binary_check_returns_bool() {
        // Asserts the function returns without panicking; `tcode` may or may not
        // be on PATH in CI so we do not assert the result.
        let _ = TcodeAdapter::tcode_available();
    }

    /// #13833: the finish report is a fixed 24 bytes in a POSIX shell plus the
    /// `tm` path, and a task that fits with it is sent while one that does not is
    /// refused.
    #[test]
    fn the_launch_line_reports_the_finish_within_the_line_limit() {
        let tm = crate::core::spawn_disclaim::launch_wrapper_bin().expect("tm path");
        let line = with_finish_report("x", "\"$?\"").expect("tm path");
        assert_eq!(
            line,
            format!("x; {} __run-finished \"$?\"", shell_single_quote(&tm))
        );
        let quotes = tm.matches('\'').count();
        let tail = 24 + tm.len() + 3 * quotes;
        assert_eq!(line.len(), 1 + tail);
        assert_eq!(finish_tail("x", "/a'b/tm", "$status").len(), 1 + 27 + 7 + 3);

        let limit = crate::core::tmux::MAX_PANE_COMMAND_BYTES;
        let base = build_spawn_command(Path::new("/tmp"), "", TEST_SESSION_ID).len();
        let fits = "x".repeat(limit - base - tail);
        for (task, sent) in [(fits.clone(), true), (fits + "x", false)] {
            let fake = FakeTmux::new();
            let result = TcodeAdapter::new(fake.clone()).send_spawn_command(
                "tmpm-test",
                Path::new("/tmp"),
                &task,
                TEST_SESSION_ID,
            );
            assert_eq!(result.is_ok(), sent, "task of {} bytes", task.len());
            let sends = fake.sends.lock().expect("send log mutex");
            assert_eq!(sends.len(), usize::from(sent));
        }
    }

    /// #13833: a real `sh` runs the whole plain launch line, with stubs for
    /// `tcode` and `tm`. The verb gets the exit status of `tcode`, whether it
    /// ended by itself or was killed. The stub `tm` sits in a directory whose
    /// name holds a `'`, so the quoting runs too.
    #[cfg(unix)]
    #[test]
    fn a_plain_launch_line_reports_every_exit_status_of_tcode() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let bin = dir.path().join("stub's dir");
        std::fs::create_dir(&bin).expect("stub dir");
        let calls = dir.path().join("calls");
        let tm = bin.join("tm");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\n",
            shell_single_quote(&calls.to_string_lossy())
        );
        trusty_common::exec_stub::write_executable(&tm, script).expect("stub tm");
        let fake = FakeTmux::new();
        TcodeAdapter::new(fake.clone())
            .send_spawn_command("t", dir.path(), "some task", TEST_SESSION_ID)
            .expect("launch");
        let real = shell_single_quote(&finish_report_bin().expect("tm path"));
        let stub = shell_single_quote(&tm.to_string_lossy());
        let sent = fake.sends.lock().expect("send log mutex")[0].1.clone();
        let line = sent.replace(&real, &stub);
        assert_ne!(line, sent, "the line names this binary");
        let path = std::env::var_os("PATH").unwrap_or_default();
        let entries = std::iter::once(bin.clone()).chain(std::env::split_paths(&path));
        let path = std::env::join_paths(entries).expect("join PATH");
        for (body, status) in [
            ("exit 0", 0),
            ("exit 3", 3),
            ("exit 4", 4),
            ("exit 5", 5),
            ("exit 6", 6),
            ("kill -9 $$", 137),
        ] {
            let _ = std::fs::remove_file(&calls);
            let script = format!("#!/bin/sh\n{body}\n");
            trusty_common::exec_stub::write_executable(&bin.join("tcode"), script)
                .expect("stub tcode");
            let out = Command::new("sh")
                .args(["-c", &line])
                .env("PATH", &path)
                .stdin(Stdio::null())
                .output()
                .expect("sh runs");
            let logged = std::fs::read_to_string(&calls).unwrap_or_default();
            assert_eq!(logged, format!("__run-finished {status}\n"), "{out:?}");
        }
    }

    /// #13833: a fish pane gets `$status`, on both runtimes: fish rejects `$?`
    /// and would drop the whole line, `tcode` with it.
    #[test]
    fn a_fish_pane_is_sent_no_posix_status_word() {
        let dir = tempfile::tempdir().expect("tempdir");
        let binary = fake_tcode(&dir, "echo micro");
        let fake = FakeTmux::new();
        *fake.pane_shell.lock().expect("shell") = Some("-fish".to_owned());
        for adapter in [
            TcodeAdapter::new(fake.clone()),
            micro_adapter(&fake, binary.clone()),
        ] {
            adapter
                .send_spawn_command("t", Path::new("/tmp/ws"), "some task", TEST_SESSION_ID)
                .expect("launch");
        }
        let sends = fake.sends.lock().expect("send log mutex");
        assert!(sends[0].1.ends_with(" __run-finished $status"), "{sends:?}");
        for (_, line) in sends.iter() {
            assert!(!line.contains("$?"), "{line}");
        }
    }

    /// #13833, #13808: a real `sh` runs the micro tail and marker behind a
    /// stand-in for `tcode`. The report runs only after status 0, and the
    /// marker prints `tcode`'s status even when the report itself fails.
    #[cfg(unix)]
    #[test]
    fn the_micro_marker_reports_the_status_of_tcode_not_of_the_finish_report() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let calls = dir.path().join("calls");
        let tm = dir.path().join("stub's tm");
        for (status, report, logged) in [
            (0, 0, "__run-finished 0\n"),
            (0, 1, "__run-finished 0\n"),
            (3, 0, ""),
        ] {
            let _ = std::fs::remove_file(&calls);
            let script = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nexit {report}\n",
                shell_single_quote(&calls.to_string_lossy())
            );
            trusty_common::exec_stub::write_executable(&tm, script).expect("stub tm");
            let run = format!("sh -c 'exit {status}'");
            let line =
                micro_finish_tail(&run, &tm.to_string_lossy()) + &micro_exit_marker("\"$?\"");
            let out = Command::new("sh")
                .args(["-c", &line])
                .stdin(Stdio::null())
                .output()
                .expect("sh runs");
            let shown = String::from_utf8_lossy(&out.stdout).into_owned();
            let marker = format!("{MICRO_EXIT_PREFIX}{status}:");
            assert!(shown.starts_with(&marker), "{line}: {out:?}");
            let got = std::fs::read_to_string(&calls).unwrap_or_default();
            assert_eq!(got, logged, "{line}");
        }
    }

    #[test]
    fn tcode_adapter_spawn_sends_run_task() {
        // The send/command-construction path must be exercised in EVERY CI run,
        // regardless of whether a real `tcode` binary is on PATH. We therefore
        // drive `send_spawn_command` (the post-availability-check half of
        // `spawn`) directly: it needs only the `FakeTmux` driver, never a real
        // binary, so the launch-line assertion below runs unconditionally.
        let fake = FakeTmux::new();
        let adapter = TcodeAdapter::new(fake.clone());
        adapter
            .send_spawn_command("tmpm-test", Path::new("/tmp"), "some task", TEST_SESSION_ID)
            .expect("send_spawn_command");
        let sends = fake.sends.lock().expect("send log mutex");
        assert_eq!(sends.len(), 1);
        assert_eq!(sends[0].0, "tmpm-test");
        // #13833: the launch line ends with the finish report.
        let line = build_spawn_command(Path::new("/tmp"), "some task", TEST_SESSION_ID);
        assert_eq!(
            sends[0].1,
            with_finish_report(&line, "\"$?\"").expect("tm path")
        );
        // #2157 item 1: durable publish alongside the pane-shell export.
        let env_sets = fake.env_sets.lock().expect("env-set log mutex");
        assert!(
            env_sets.iter().any(|(name, key, value)| name == "tmpm-test"
                && key == "TM_MANAGED_SESSION_ID"
                && value == TEST_SESSION_ID),
            "send_spawn_command must call tmux set-environment with TM_MANAGED_SESSION_ID: {env_sets:?}"
        );
    }

    /// #8233 review (HIGH): this adapter's line length is dominated by the
    /// free-form `task`, so before the guard a task over ~960 bytes reproduced
    /// the original defect here — the tty dropped the tail in the kernel and
    /// `tcode` ran a SILENTLY truncated task. Refusing is the remedy: `tcode
    /// run-task` takes the task as an argv token with no file form, and running
    /// a task nobody wrote is worse than running none.
    #[test]
    fn tcode_spawn_refuses_a_task_that_would_truncate() {
        let fake = FakeTmux::new();
        let adapter = TcodeAdapter::new(fake.clone());
        let task = "x".repeat(crate::core::tmux::MAX_PANE_COMMAND_BYTES + 1);

        let err = adapter
            .send_spawn_command("tmpm-test", Path::new("/tmp"), &task, TEST_SESSION_ID)
            .expect_err("an over-length task must be refused, never truncated");

        assert!(err.to_string().contains("#8233"), "{err}");
        assert!(
            fake.sends.lock().expect("send log mutex").is_empty(),
            "nothing may be typed when the line is refused"
        );
    }

    #[test]
    fn tcode_adapter_spawn_errors_when_binary_missing() {
        // The availability gate must short-circuit with `BinaryNotFound` and
        // send NOTHING when `tcode` is absent. We can only assert this branch
        // deterministically when the binary is genuinely off PATH; when it is
        // present (e.g. a dev machine with trusty-code installed) we assert the
        // happy path instead so the test is meaningful in both environments.
        let fake = FakeTmux::new();
        let adapter = TcodeAdapter::new(fake.clone());
        let result = adapter.spawn(
            "tmpm-test",
            Path::new("/tmp"),
            "some task",
            TEST_SESSION_ID,
            &[],
        );
        if TcodeAdapter::tcode_available() {
            assert!(result.is_ok(), "spawn should succeed when tcode is on PATH");
            assert_eq!(fake.sends.lock().expect("send log mutex").len(), 1);
        } else {
            assert!(
                matches!(result, Err(RuntimeError::BinaryNotFound(_))),
                "spawn must report BinaryNotFound when tcode is absent: {result:?}"
            );
            assert!(
                fake.sends.lock().expect("send log mutex").is_empty(),
                "no command may be sent when the binary is missing"
            );
        }
    }
}
