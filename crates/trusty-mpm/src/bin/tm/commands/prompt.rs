//! `tm prompt` — one headless PM run, like `claude -p` (#9879).
//!
//! Why: a script, cron job or CI step needs to run one prompt through the tm
//! PM and read its answer, with no tmux pane, no TTY and no session left
//! behind.
//! What: [`run`] reads the prompt (argument, or stdin for `-` or none),
//! composes the same deployment and `claude` launch spec `tm launch` builds
//! for the project's own checkout ([`compose`]), appends
//! `-p --output-format stream-json --verbose`, and hands the command to
//! [`super::prompt_run::run_child`]. No tmux session is made and `tm prompt`
//! registers nothing itself: the run's own hooks record it with the daemon,
//! and its `SessionEnd` leaves that record Stopped, never live (#9879 AC4).
//! A run tm kills on a timeout or a signal runs no `SessionEnd` hook, so
//! [`end_killed_record`] posts that run's `SessionEnd` itself. With no daemon
//! to reach, [`warn_if_unrecorded`] says so and the run goes on. Claude Code
//! records its own transcript as for any session.
//! Test: `prompt_tests.rs` (args, prompt source, argv) and
//! `tests/tm_prompt_9879.rs` (the built `tm` against a fake `claude`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};

use super::prompt_run::{EXIT_FAILED, Report, report, run_child};

/// Default `--timeout-secs`: 30 minutes.
pub(crate) const DEFAULT_TIMEOUT_SECS: u64 = 1800;
/// Exit code for a usage error (empty prompt, bad project).
const EXIT_USAGE: i32 = 2;

/// Arguments of `tm prompt`.
///
/// Test: `cli_parses_prompt_with_text`, `cli_parses_prompt_defaults`.
#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptArgs {
    /// Project directory the PM runs in.
    pub project: String,
    /// The prompt. `-` or absent reads it from stdin.
    pub prompt: Option<String>,
    /// Print one JSON object `{result, is_error, cost_usd, session_id,
    /// duration_ms}` instead of the result text.
    #[arg(long)]
    pub json: bool,
    /// Kill the run after this many seconds (exit 124).
    #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECS)]
    pub timeout_secs: u64,
}

/// `tm prompt` entry point; returns the process exit code.
///
/// Why: every failure must reach the caller as a non-zero code with a reason
/// on stderr, never as a printed result (Fail-Open Check).
/// What: prompt source → composition → signal handlers → [`run_child`] →
/// [`report`]. A composition or spawn error exits [`EXIT_FAILED`]; a usage
/// error exits [`EXIT_USAGE`]. The PM prompt file is removed on every path.
/// Test: `tm_prompt_9879.rs` (`a_success_prints_the_result_and_exits_zero`,
/// `an_error_result_exits_nonzero_and_prints_no_result`,
/// `prompt_bare_shape_in_a_checkout_is_refused_before_any_write`, …).
pub(crate) async fn run(args: PromptArgs) -> i32 {
    let prompt = match read_prompt(args.prompt.as_deref(), std::io::stdin()) {
        Ok(p) => p,
        Err(e) => return fail(EXIT_USAGE, &e),
    };
    let dir = match std::fs::canonicalize(&args.project) {
        Ok(d) => d,
        Err(e) => {
            let e = anyhow::anyhow!("project directory '{}': {e}", args.project);
            return fail(EXIT_USAGE, &e);
        }
    };
    if let Err(e) = trusty_mpm::core::harness_root::refuse_bare_shape_in_a_checkout(&dir) {
        return fail(EXIT_USAGE, &e);
    }
    // #12077 part A: `claude` runs as this process's child, on the tmux
    // server of the calling pane; refused before any other step.
    let opted_in = trusty_mpm::core::claude_sandbox::sandbox_opted_in();
    if let Err(e) =
        trusty_mpm::core::claude_sandbox::require_direct_child_on_workspace_server(opted_in, &dir)
    {
        return fail(EXIT_FAILED, &anyhow::Error::new(e));
    }
    let home = match super::launch_home::launch_home() {
        Ok(h) => h,
        Err(e) => return fail(EXIT_FAILED, &e),
    };
    let composed = match compose(&dir, home.as_deref()) {
        Ok(c) => c,
        Err(e) => return fail(EXIT_FAILED, &e),
    };
    let shutdown = match shutdown_signal() {
        Ok(s) => s,
        Err(e) => return fail(EXIT_FAILED, &e),
    };
    warn_if_unrecorded().await; // #9879: degrade, never fail closed.
    let cmd = headless_command(&composed.spec);
    let timeout = Duration::from_secs(args.timeout_secs);
    let end = run_child(cmd, &prompt, timeout, shutdown).await;
    drop(composed); // removes the prompt file before any output
    // #9879: a killed run ran no SessionEnd hook; end its record here.
    if let Some(id) = end.as_ref().ok().and_then(|e| e.killed_session_id()) {
        end_killed_record(id, &dir).await;
    }
    match end {
        Ok(end) => emit(&report(&end, args.json)),
        Err(e) => fail(EXIT_FAILED, &e),
    }
}

/// How long [`warn_if_unrecorded`] waits for the daemon's health answer.
const RECORD_PROBE: Duration = Duration::from_secs(2);

/// Warn on stderr when the daemon that records the run cannot be reached.
///
/// Why: the run is recorded by its own hooks, which drop their events when no
/// daemon answers (#9879 AC4). `tm prompt` must still run, but must not leave
/// the caller believing the run was recorded.
/// What: resolves the daemon locator as a hook does and probes `GET /health`
/// within [`RECORD_PROBE`]; any failure prints one warning naming the cause.
/// It never fails the run.
/// Test: `an_unreachable_daemon_warns_and_the_run_still_succeeds`,
/// `a_run_is_recorded_and_ends_stopped`.
async fn warn_if_unrecorded() {
    let url = trusty_mpm::core::resolve_daemon_url(None);
    let daemon = trusty_mpm::client::DaemonClient::new(url);
    let probe = async {
        let answer = daemon.get("/health").timeout(RECORD_PROBE).send().await?;
        answer.error_for_status().map(drop)
    };
    if let Err(e) = probe.await {
        eprintln!(
            "tm prompt: warning: the tm daemon cannot be reached ({e}); this run will not \
             be recorded in `tm sessions`"
        );
    }
}

/// End the record of a run tm killed (#9879 AC4).
///
/// Why: SIGKILL of the run's group runs no `SessionEnd` hook, so the record
/// its `SessionStart` registered would read Active until the reaper removes
/// it.
/// What: posts one headless-marked `SessionEnd` for `session_id` through the
/// hook transport (`hook_notify::post_lifecycle_via_socket`), so the daemon's
/// headless `SessionEnd` branch marks the record Stopped. Best-effort and
/// bounded at 2 s; it prints nothing, because [`warn_if_unrecorded`] already
/// named an unreachable daemon, and it never changes the exit code.
/// Test: `a_timed_out_run_leaves_its_record_stopped`.
async fn end_killed_record(session_id: &str, dir: &Path) {
    use trusty_mpm::core::headless_prompt::{HEADLESS_PROMPT_VALUE, mark_payload};
    let mut payload = serde_json::json!({
        "hook_event_name": "SessionEnd",
        "session_id": session_id,
        "cwd": dir.to_string_lossy(),
        "reason": "other",
    });
    mark_payload(&mut payload, Some(HEADLESS_PROMPT_VALUE));
    let body = serde_json::json!({
        "session_id": session_id,
        "event": "SessionEnd",
        "payload": payload,
    });
    let url = trusty_mpm::core::resolve_daemon_url(None);
    let client = trusty_mpm::client::http_client::default_client();
    super::hook_notify::post_lifecycle_via_socket(&client, &url, &body).await;
}

fn fail(code: i32, err: &anyhow::Error) -> i32 {
    eprintln!("tm prompt: {err:#}");
    code
}

fn emit(r: &Report) -> i32 {
    if let Some(out) = &r.stdout {
        println!("{out}");
    }
    if let Some(err) = &r.stderr {
        eprintln!("{err}");
    }
    r.code
}

/// The prompt text: `arg`, or all of `stdin` when `arg` is `-` or absent.
///
/// # Errors
///
/// Stdin cannot be read, or the prompt is empty after trimming.
///
/// Test: `prompt_comes_from_the_argument`, `prompt_dash_or_none_reads_stdin`,
/// `an_empty_prompt_is_refused`.
pub(crate) fn read_prompt(arg: Option<&str>, mut stdin: impl std::io::Read) -> Result<String> {
    let text = match arg {
        Some(p) if p != "-" => p.to_owned(),
        _ => {
            let mut buf = String::new();
            stdin
                .read_to_string(&mut buf)
                .context("could not read the prompt from stdin")?;
            buf
        }
    };
    anyhow::ensure!(!text.trim().is_empty(), "the prompt is empty");
    Ok(text)
}

/// The launch spec plus the PM prompt file it names, removed on drop.
pub(crate) struct Composed {
    /// The `claude` launch `tm launch` would start in its pane.
    pub spec: trusty_mpm::runtime::launch_spec::LaunchSpec,
    prompt_file: PathBuf,
}

impl Drop for Composed {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.prompt_file);
    }
}

/// Deploy the framework into `dir` and build the `claude` spec `tm launch` uses.
///
/// Why: acceptance needs the same PM instructions, agents, skills, MCP and
/// hooks as `tm launch`; reusing its steps keeps the two from drifting.
/// What: the steps of `tm launch` for a checkout run in place (no
/// `--worktree`), minus the launch registration and tmux: the Claude Code
/// version floor, `prepare_isolated_session_under` (agents, skills, output
/// style), the config-dir relocation, the PM prompt for the resolved profile,
/// the sandbox, the MCP and `--settings` carrier files, and
/// [`super::launch::launch_claude_spec`].
///
/// # Errors
///
/// Every refusal `tm launch` makes before it starts `claude`.
fn compose(dir: &Path, home: Option<&Path>) -> Result<Composed> {
    use trusty_mpm::core::{config::MpmConfig, content_source, session_launch, session_profile};
    trusty_mpm::core::architect_claude_version::require_for_dir(dir)?;
    let origin = trusty_mpm::core::git_origin::get_origin_url(dir).map_err(anyhow::Error::msg)?;
    match session_launch::prepare_isolated_session_under(dir, origin.as_deref(), home) {
        Ok(prep) => {
            for err in &prep.roster_errors {
                eprintln!(
                    "error: roster provisioning gap for {}: {err}",
                    dir.display()
                );
            }
            super::launch_notices::emit_asset_notices(&prep.printed_notices());
        }
        Err(e) if e.is_fatal() => anyhow::bail!("{e}"),
        Err(e) => eprintln!(
            "warning: session prep failed for {} (non-fatal): {e}",
            dir.display()
        ),
    }
    let config_dir = super::launch_home::relocate_config_dir(dir, home);
    let mpm_cfg = MpmConfig::load_effective_default(Some(dir));
    let content = content_source::framework_content_for(dir)
        .map_err(|err| anyhow::anyhow!("cannot compose the PM instructions: {err}"))?;
    let cli = session_launch::cli_launch(&content, dir, origin.as_deref());
    // #8878: a direct child has no tmux session to bind, so an Architect is refused.
    anyhow::ensure!(
        !cli.profile.is_architect(),
        "{} runs the supervisor profile; tm prompt cannot bind an Architect. \
         Use `tm fleet relaunch` instead",
        dir.display()
    );
    let pm_model = session_profile::launch_model(cli.profile, &mpm_cfg);
    let prompt_file = trusty_mpm::core::model_inject::write_pm_prompt_file_in(
        &std::env::temp_dir(),
        &cli.prompt,
        dir,
        "prompt",
    )?;
    let composed = |spec| Composed {
        spec,
        prompt_file: prompt_file.clone(),
    };
    let built = (|| -> Result<_> {
        super::launch_home::apply_sandbox(dir, home, config_dir.as_deref(), cli.profile)?;
        let files =
            // #12077 part A: no `TM_WORKSPACE_TMUX` refusal; `run` checked `$TMUX`.
            super::launch_home::direct_child_launch_files(
                dir,
                config_dir.as_deref(),
                home,
                cli.profile,
            )?;
        super::launch::launch_claude_spec(
            dir,
            trusty_mpm::core::alt_screen::operator_config_root().as_deref(),
            &pm_model,
            Some(prompt_file.as_path()),
            config_dir.as_deref(),
            &cli.env,
            &files,
        )
    })();
    match built {
        Ok(spec) => Ok(composed(spec)),
        Err(e) => {
            let _ = std::fs::remove_file(&prompt_file);
            Err(e)
        }
    }
}

/// The flags that turn the interactive launch into one print-mode run.
pub(crate) const HEADLESS_ARGS: [&str; 4] = ["-p", "--output-format", "stream-json", "--verbose"];

/// `spec`'s command with [`HEADLESS_ARGS`] appended and the headless mark
/// ([`trusty_mpm::core::headless_prompt::HEADLESS_PROMPT_ENV`]) set; the
/// prompt goes to stdin.
///
/// Test: `headless_command_appends_print_mode_flags`.
pub(crate) fn headless_command(
    spec: &trusty_mpm::runtime::launch_spec::LaunchSpec,
) -> std::process::Command {
    let mut cmd = spec.to_command();
    cmd.args(HEADLESS_ARGS);
    // #9879: every hook the child runs tells the daemon to record no session.
    cmd.env(
        trusty_mpm::core::headless_prompt::HEADLESS_PROMPT_ENV,
        trusty_mpm::core::headless_prompt::HEADLESS_PROMPT_VALUE,
    );
    cmd
}

/// A future resolving to the number of the first SIGINT, SIGTERM, SIGHUP
/// or SIGQUIT.
///
/// # Errors
///
/// A handler cannot be installed; the run is refused rather than started
/// without a way to end its child on a signal.
fn shutdown_signal() -> Result<impl std::future::Future<Output = i32>> {
    use tokio::signal::unix::{SignalKind, signal};
    let install = |kind: SignalKind, name: &str| {
        signal(kind).with_context(|| format!("could not install {name} handler"))
    };
    let mut int = install(SignalKind::interrupt(), "SIGINT")?;
    let mut term = install(SignalKind::terminate(), "SIGTERM")?;
    // #9879: a hangup or quit would otherwise end tm and orphan the group.
    let mut hup = install(SignalKind::hangup(), "SIGHUP")?;
    let mut quit = install(SignalKind::quit(), "SIGQUIT")?;
    Ok(async move {
        tokio::select! {
            _ = int.recv() => libc::SIGINT,
            _ = term.recv() => libc::SIGTERM,
            _ = hup.recv() => libc::SIGHUP,
            _ = quit.recv() => libc::SIGQUIT,
        }
    })
}

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod tests;
