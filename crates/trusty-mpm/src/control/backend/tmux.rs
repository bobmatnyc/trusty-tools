//! tmux execution backend: `tmux send-keys` + `capture-pane` behind the trait.
//!
//! Why: existing tmux session launch is implemented inline throughout the
//! daemon (`session_manager`, `real_tmux`, launch commands). Wrapping it
//! behind `SessionBackend` makes the `SessionActor` backend-agnostic and
//! preserves the #1452 RAII reaping discipline without regressing any tmux
//! behavior operators depend on today.
//! What: [`TmuxBackend`] owns a named tmux session (§5.2's
//! `tm:<project-id>:<sessionNo>`, spelled `tm_<project-id>_<sessionNo>` since
//! #13643) and implements `send` via `tmux send-keys`,
//! `recv` via periodic `tmux capture-pane -p`, and `stop` via
//! `tmux kill-session`. Output is unstructured pane text wrapped in
//! `SessionEvent::Output { structured: None }`.
//! Test: `tmux_backend_session_name`, `tmux_backend_constructs_without_spawning`
//! in the inline test module. Integration tests require a live `tmux` binary
//! and are marked `#[ignore]`.

use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::Utc;
use tokio::time::Duration;
use tracing::{debug, warn};

use crate::control::event::SessionEvent;
use crate::control::id::ControlSessionId;
use crate::core::tmux::TmuxTarget;
use crate::daemon::tmux::TmuxDriver;
use crate::session_manager::inject_record::InjectSlot;

use super::{SessionBackend, SessionInput};

/// How long `recv()` parks when the pane is idle (empty or unchanged).
///
/// Why: without a park point the actor's `select!` loop would call
/// `capture-pane` in a tight spin at 100% CPU. 200 ms is responsive
/// enough for interactive output while being gentle on the executor.
/// Exposed as a named constant so callers and tests can reference it.
/// The compile-time assertion below guards against accidental zeroing.
pub const TMUX_POLL_INTERVAL_MS: u64 = 200;

// Compile-time guard: if TMUX_POLL_INTERVAL_MS is accidentally set to 0
// the idle-park fix regresses to a busy-spin. Fail the build instead.
const _: () = assert!(TMUX_POLL_INTERVAL_MS > 0, "poll interval must be > 0ms");

/// Derive the tmux session name for a control-plane session.
///
/// Why: §5.2 names the session after its project and number so operators can
/// run `tmux attach -t tm_trusty-tools_0` without consulting a registry. The
/// name must hold no `:` or `.`: tmux 3.6 rewrites them to `_`, tmux 3.7
/// stores them and then splits every `-t` target at the first `:` (#13643).
/// What: formats `tm_<project_id>_<n>` from a `ControlSessionId`, with any
/// `:` or `.` mapped to `_`. This is the one name `TmuxBackend` creates,
/// sends to and kills.
/// Test: `tmux_backend_session_name`,
/// `create_send_and_kill_share_one_colon_free_name_13643`.
pub fn tmux_session_name(session_id: &ControlSessionId) -> String {
    // #13643: build the stored form once; tmux 3.7 keeps a `:` it is given.
    let name = match session_id.parse_parts() {
        Some((proj, n)) => format!("tm_{proj}_{n}"),
        // Not reached in practice: SessionCounter always produces valid IDs.
        None => format!("tm_{}", session_id.as_str()),
    };
    name.replace([':', '.'], "_")
}

/// Build the shell command line that launches Claude Code in the tmux pane.
///
/// Why: this string is typed into the pane's interactive shell as literal
/// keystrokes (`TmuxDriver::send_line`), so any caller-supplied value
/// interpolated into it is a command-injection sink (#6197). Both fields are
/// shell-quoted here so metacharacters are inert at the sink itself,
/// independent of any HTTP-boundary validation — the two defenses are
/// deliberately redundant. Quoting `claude_cmd` does not break PATH resolution:
/// a quoted `'claude'` still resolves on PATH.
/// What: quotes `claude_cmd` via `shlex::try_quote`; when `prompt_file` is
/// present, quotes it too and appends `--append-system-prompt-file <quoted>`.
/// Returns `Err` only when a value is not shell-quotable (interior NUL).
/// #12077 part 4c (Q3): `settings` appends `--settings <quoted file>`, the
/// worker's carrier body.
/// Test: `build_claude_command_quotes_metacharacters`,
/// `build_claude_command_quotes_claude_cmd`, `build_claude_command_plain`,
/// `build_claude_command_carries_the_settings_body_12077`.
fn build_claude_command(
    claude_cmd: &str,
    prompt_file: Option<&std::path::Path>,
    settings: Option<&std::path::Path>,
) -> Result<String> {
    let mut line = shlex::try_quote(claude_cmd)
        .context("claude_cmd is not shell-quotable")?
        .into_owned();
    if let Some(pf) = prompt_file {
        let quoted_pf = shlex::try_quote(&pf.to_string_lossy())
            .context("prompt_file path is not shell-quotable")?
            .into_owned();
        line.push_str(&format!(" --append-system-prompt-file {quoted_pf}"));
    }
    if let Some(file) = settings {
        let quoted = shlex::try_quote(&file.to_string_lossy())
            .context("settings path is not shell-quotable")?
            .into_owned();
        line.push_str(&format!(" --settings {quoted}"));
    }
    Ok(line)
}

/// The line typed into the control-plane backend's pane: [`build_claude_command`]
/// behind an `env` carrying the config-decided renderer (#8405).
///
/// Why: this pane is a tmux pane like any other managed one, so without the
/// assignment the tmux server's inherited `CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN`
/// decided the renderer here too.
/// What: `env <env_unset_flags> <configured_shell_assignments>
/// <build_claude_command>`, with the renderer
/// [`crate::core::alt_screen::configured_alternate_screen_in`] reads from
/// `config_root`. The operand values are `0`/`1` or the pinned
/// `${NAME-default}` form, so nothing caller-supplied enters the prefix.
/// Test: `pane_claude_line_follows_the_configured_renderer`,
/// `pane_claude_line_never_passes_on_the_profile_stamp`.
pub(crate) fn pane_claude_line(
    config_root: Option<&std::path::Path>,
    claude_cmd: &str,
    prompt_file: Option<&std::path::Path>,
    settings: Option<&std::path::Path>,
) -> Result<String> {
    let assignments = crate::core::alt_screen::configured_shell_assignments(
        crate::core::alt_screen::configured_alternate_screen_in(config_root),
    );
    // #8453: the shared scrub, so a supervisor's profile stamp in the tmux
    // server's environment never reaches this child; the `-u` flags must
    // precede every assignment (POSIX `env`).
    Ok(format!(
        "env{} {assignments} {}",
        crate::core::claude_env_scrub::env_unset_flags(),
        build_claude_command(claude_cmd, prompt_file, settings)?
    ))
}

/// State for the tmux session backend.
///
/// Why: the actor needs to know the tmux session name to issue subsequent
/// send-keys and capture-pane commands, and needs the TmuxDriver to execute
/// them. Spawned = false until `spawn()` succeeds.
/// What: holds session identity, the driver, and a spawned flag.
/// Test: `tmux_backend_constructs_without_spawning`.
pub struct TmuxBackend {
    session_id: ControlSessionId,
    tmux_name: String,
    driver: TmuxDriver,
    /// Tracks whether `kill_session` should be called on `stop`/`Drop`.
    spawned: bool,
    /// Lines to capture on each `recv()` poll (configurable; default 100).
    capture_lines: u32,
    /// Last pane content seen; used to suppress duplicate Output events and
    /// to detect idle (unchanged) pane so we park instead of spin.
    last_pane_content: String,
    /// Where each delivered text is reported (#9167 AC5); empty until attached.
    inject: InjectSlot,
}

impl TmuxBackend {
    /// This backend reporting each delivered text through `slot` (#9167 AC5).
    pub fn with_inject_slot(mut self, slot: InjectSlot) -> Self {
        self.inject = slot;
        self
    }

    /// Create and register a new tmux session for the given session ID.
    ///
    /// Why: session creation is kept in `new()` so the `SessionActor` can
    /// detect spawn failure immediately rather than deferring to the first
    /// `recv()` call.
    /// What: discovers the `tmux` binary; builds the `claude` line; creates a
    /// detached tmux session named [`tmux_session_name`] in `workdir`; sends
    /// the line. Returns `Err` if `tmux` is unavailable, the line cannot be
    /// built, or session creation or the send fails. A failed send kills the
    /// session only when `has-session` said it was absent before the create
    /// (#13643).
    /// Test: `tmux_backend_constructs_without_spawning`,
    /// `a_failed_spawn_leaves_no_session_13643` (both need tmux, `#[ignore]`),
    /// `a_failed_start_keeps_a_session_that_was_there_13643` (stub tmux).
    pub fn new(
        session_id: ControlSessionId,
        workdir: impl Into<std::path::PathBuf>,
        prompt_file: Option<std::path::PathBuf>,
        settings: Option<std::path::PathBuf>,
        claude_cmd: String,
        capture_lines: u32,
    ) -> Result<Self> {
        let workdir = workdir.into();
        let tmux_name = tmux_session_name(&session_id);
        let driver = TmuxDriver::discover()
            .with_context(|| format!("tmux unavailable for session {session_id}"))?;

        // Build the `claude` start command. #6197: `cmd_str` is typed into the
        // pane's shell as literal keystrokes (`send_line`), so both interpolated
        // fields are shell-quoted at the sink — see `build_claude_command`.
        // #8405: the operator's config decides the renderer.
        // #13643: built before the session exists, so its failure leaves none.
        let cmd_str = pane_claude_line(
            crate::core::alt_screen::operator_config_root().as_deref(),
            &claude_cmd,
            prompt_file.as_deref(),
            settings.as_deref(),
        )
        .with_context(|| format!("building claude command for session {session_id}"))?;

        // #13643: `create_session` renders `-A`, so it adopts a live session of
        // this name; one that was there before is never ours to kill. "Cannot
        // answer" counts as there. Two ids can share a name (`a.b`, `a_b`).
        let absent_before = driver.session_absent(&tmux_name);

        // Create a new detached tmux session in the project directory.
        let workdir_str = workdir.to_string_lossy().to_string();
        driver
            .create_session(&tmux_name, Some(&workdir_str))
            .with_context(|| {
                format!("failed to create tmux session {tmux_name} in {workdir_str}")
            })?;

        let target = TmuxTarget::session(&tmux_name);
        // #8233 review round 2 (finding 5): `send_line` types straight into the
        // pane's canonical-mode tty with no length guard, so a long `claude_cmd`
        // or prompt-file path silently lost its tail here exactly as it did on
        // the managed path. `send_command_line` refuses an over-length line
        // instead of letting the kernel truncate it.
        let started = driver.send_command_line(&target, &cmd_str);
        // #13643: no `Self` exists yet, so `Drop` cannot reap a failed start.
        if started.is_err()
            && absent_before
            && let Err(e) = driver.kill_session(&tmux_name)
        {
            warn!(
                session_id = %session_id,
                tmux_name = %tmux_name,
                "kill_session after a failed start failed: {e}"
            );
        }
        started.with_context(|| format!("failed to start claude in tmux session {tmux_name}"))?;

        debug!(
            session_id = %session_id,
            tmux_name = %tmux_name,
            "tmux backend spawned"
        );

        Ok(Self {
            session_id,
            tmux_name,
            driver,
            spawned: true,
            capture_lines,
            last_pane_content: String::new(),
            inject: InjectSlot::default(),
        })
    }
}

#[async_trait]
impl SessionBackend for TmuxBackend {
    /// Send input to the tmux session via `tmux send-keys`.
    ///
    /// Why: operators and the SM agent send text commands to the Claude Code
    /// TUI through the write-lock path; the tmux backend relays them as
    /// send-keys (NOT via stdin/stdout pipes, to preserve the interactive TUI).
    /// What: calls `TmuxDriver::send_line` to inject `msg.text + Enter` into
    /// the tmux pane.
    /// A delivered text is one `message` event (#9167 AC5); a failed send, none.
    /// Test: `a_delivered_send_is_one_message_event_9167`,
    /// `a_failed_send_records_nothing_9167`; the live path is an integration
    /// test (`#[ignore]`).
    async fn send(&mut self, msg: SessionInput) -> Result<()> {
        let target = TmuxTarget::session(&self.tmux_name);
        self.driver
            .send_line(&target, &msg.text)
            .with_context(|| format!("send-keys to tmux session {} failed", self.tmux_name))?;
        self.inject.record(&self.tmux_name, &msg.text);
        Ok(())
    }

    /// Capture the tmux pane and return new output as `SessionEvent::Output`.
    ///
    /// Why: the actor polls `recv()` to pick up new pane output and broadcast
    /// it to observers. Without a park point the actor's `select!` loop would
    /// call `capture-pane` in a tight spin at ~100% CPU when the pane is idle.
    /// What: runs `capture-pane -p -S -<lines>` via `TmuxDriver::capture`
    /// (#2398 architecture consolidation — this used to shell out to a bare
    /// `tmux` independently via a private `run_tmux_cmd` helper; reusing
    /// `TmuxDriver`'s own public `capture` method, which already routes
    /// through the crate's shared tmux entry point, removed that duplicate
    /// implementation entirely). If the pane is empty OR its content is
    /// unchanged since the last call, parks for `TMUX_POLL_INTERVAL_MS`
    /// before returning an empty batch — giving the executor a chance to service
    /// other tasks. Only emits an `Output` event when the pane content has
    /// actually changed (diff vs `last_pane_content`). Returns `None` when the
    /// tmux session no longer exists (treating it as a clean exit).
    /// Test: `tmux_recv_parks_when_idle`.
    async fn recv(&mut self) -> Option<Result<Vec<SessionEvent>>> {
        let target = TmuxTarget::session(&self.tmux_name);
        match self
            .driver
            .capture(&target, Some(self.capture_lines))
            .with_context(|| format!("capture-pane for tmux session {} failed", self.tmux_name))
        {
            Ok(output) => {
                let is_empty = output.trim().is_empty();
                let is_unchanged = !is_empty && output == self.last_pane_content;

                if is_empty || is_unchanged {
                    // Pane idle: park so the executor isn't starved.
                    tokio::time::sleep(Duration::from_millis(TMUX_POLL_INTERVAL_MS)).await;
                    return Some(Ok(vec![]));
                }

                // New content: record it and emit an Output event.
                self.last_pane_content = output.clone();
                let event = SessionEvent::Output {
                    session_id: self.session_id.clone(),
                    raw: output,
                    structured: None, // pane capture is unstructured text
                    ts: Utc::now(),
                };
                Some(Ok(vec![event]))
            }
            Err(e) => {
                // Most likely the tmux session no longer exists.
                warn!(
                    session_id = %self.session_id,
                    tmux_name = %self.tmux_name,
                    "tmux capture-pane failed (session may have exited): {e}"
                );
                None // treat as clean exit
            }
        }
    }

    /// Kill the tmux session and clean up.
    ///
    /// Why: §10.2 reaping contract requires the backend to terminate its
    /// tmux session on stop so no orphan sessions accumulate.
    /// What: calls `tmux kill-session -t <name>`; logs a warning on failure
    /// (session may already be gone). Marks `spawned = false` to prevent
    /// double-kill from Drop.
    /// Test: integration test (`#[ignore]`).
    async fn stop(mut self) -> Result<()> {
        if self.spawned {
            self.spawned = false;
            if let Err(e) = self.driver.kill_session(&self.tmux_name) {
                warn!(
                    session_id = %self.session_id,
                    tmux_name = %self.tmux_name,
                    "kill_session failed (may already be gone): {e}"
                );
            }
        }
        Ok(())
    }
}

impl Drop for TmuxBackend {
    /// Kill the tmux session on drop to prevent orphaned tmux sessions.
    ///
    /// Why: RAII reaping discipline (#1452) — every tmux session must be
    /// cleaned up on actor teardown even if `stop()` was not called.
    /// What: calls `driver.kill_session` only if `spawned` is still true
    /// (i.e. `stop()` has not already cleaned up).
    /// Test: side-effect-only; covered by integration cleanup suite.
    fn drop(&mut self) {
        if self.spawned
            && let Err(e) = self.driver.kill_session(&self.tmux_name)
        {
            // Log at debug level — Drop is best-effort.
            debug!(
                session_id = %self.session_id,
                "TmuxBackend::drop: kill_session failed: {e}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tmux_backend_session_name() {
        let id = ControlSessionId::new("trusty-tools", 0);
        assert_eq!(tmux_session_name(&id), "tm_trusty-tools_0");

        let id2 = ControlSessionId::new("my-proj", 3);
        assert_eq!(tmux_session_name(&id2), "tm_my-proj_3");
    }

    #[test]
    fn tmux_backend_session_name_hyphenated_project() {
        let id = ControlSessionId::new("some-long-project", 7);
        assert_eq!(tmux_session_name(&id), "tm_some-long-project_7");
    }

    /// #13643: `new-session -s`, `send-keys -t` and `kill-session -t` all name
    /// the one value `tmux_session_name` built, and it holds no `:` or `.`,
    /// so tmux 3.6 and 3.7 store and resolve the same session.
    #[test]
    fn create_send_and_kill_share_one_colon_free_name_13643() {
        use crate::core::tmux::{TmuxCommand, tmux_argv};

        for (proj, n) in [("proj", 0), ("my.proj", 3)] {
            let name = tmux_session_name(&ControlSessionId::new(proj, n));
            assert!(!name.contains([':', '.']), "stored name: {name}");

            let create = tmux_argv(&TmuxCommand::NewSession {
                name: name.clone(),
                workdir: None,
                idempotent: true,
                command: None,
            });
            let created = create
                .iter()
                .position(|a| a == "-s")
                .and_then(|i| create.get(i + 1));
            assert_eq!(created, Some(&name), "new-session -s: {create:?}");

            let send = TmuxTarget::session(&name).as_target();
            assert_eq!(send, format!("={name}:"), "send-keys -t");

            let kill = tmux_argv(&TmuxCommand::KillSession { name: name.clone() });
            assert_eq!(kill.last(), Some(&format!("={name}")), "kill-session -t");
        }
    }

    /// `TmuxBackend::new` returns an error, never a panic, when tmux cannot
    /// run; with a working tmux it spawns its session and `Drop` kills it.
    ///
    /// #6542: this used to call `new` against whatever tmux the host resolved,
    /// so under `--include-ignored` on a host WITH tmux it spawned `tm_proj_0`
    /// running the real `claude` on the operator's server. Every tmux call now
    /// resolves through a `with_tmux_binary` scope: a missing binary for the
    /// error path, a `PrivateTmuxServer` shim for the spawn path, which is
    /// skipped when tmux is absent. The server dies with the guard, panic
    /// included.
    #[test]
    #[ignore = "spawns a session on a private tmux server when tmux is on PATH"]
    #[serial_test::serial]
    fn tmux_backend_constructs_without_spawning() {
        use crate::core::tmux::with_tmux_binary;
        use crate::test_support::tmux_session::{PrivateTmuxServer, ScratchTmuxSession};

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let new_backend = || {
            TmuxBackend::new(
                ControlSessionId::new("proj", 0),
                "/tmp",
                None,
                None,
                "true".into(),
                100,
            )
        };

        let missing = std::path::PathBuf::from("/nonexistent/tmux-6542");
        let result = rt.block_on(with_tmux_binary(missing, async { new_backend() }));
        assert!(result.is_err(), "an unusable tmux must be an Err");

        let tmux_bin = crate::core::tmux::resolve_tmux_binary_or_bare();
        if !ScratchTmuxSession::tmux_available(&tmux_bin) {
            eprintln!("tmux not available; skipping the spawn half");
            return;
        }
        let server = PrivateTmuxServer::new(&tmux_bin, "backend");
        let shim = std::path::PathBuf::from(server.shim_bin());
        // #13643: the backend passes `tm_proj_0` itself, on tmux 3.6 and 3.7.
        let live = || server.query(&["has-session", "-t", "=tm_proj_0"]).is_some();
        rt.block_on(with_tmux_binary(shim, async {
            let backend = new_backend().expect("new spawns on the private server");
            assert!(live(), "the session must exist on the private server");
            drop(backend);
            assert!(!live(), "Drop must kill the session it spawned (#1452)");
        }));
    }

    /// #13643: when the start line cannot be sent, `new` returns `Err` and
    /// kills the session it created, because no `Drop` runs for it. A
    /// `claude_cmd` past `MAX_PANE_COMMAND_BYTES` makes the send refuse after
    /// `new-session` succeeded.
    #[test]
    #[ignore = "spawns a session on a private tmux server when tmux is on PATH"]
    #[serial_test::serial]
    fn a_failed_spawn_leaves_no_session_13643() {
        use crate::core::tmux::with_tmux_binary;
        use crate::test_support::tmux_session::{PrivateTmuxServer, ScratchTmuxSession};

        let tmux_bin = crate::core::tmux::resolve_tmux_binary_or_bare();
        if !ScratchTmuxSession::tmux_available(&tmux_bin) {
            eprintln!("tmux not available; skipping");
            return;
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let server = PrivateTmuxServer::new(&tmux_bin, "backend-fail");
        let shim = std::path::PathBuf::from(server.shim_bin());
        let oversized = "x".repeat(crate::core::tmux::MAX_PANE_COMMAND_BYTES + 1);
        rt.block_on(with_tmux_binary(shim, async {
            let result = TmuxBackend::new(
                ControlSessionId::new("proj", 1),
                "/tmp",
                None,
                None,
                oversized,
                100,
            );
            assert!(result.is_err(), "an over-length start line must be an Err");
        }));
        let live = server.query(&["has-session", "-t", "=tm_proj_1"]).is_some();
        assert!(!live, "a failed spawn must leave no session behind");
    }

    /// #13643: `-A` adopts a session that already has this name, so a failed
    /// start must not kill it. A stub `tmux` answers `has-session` with exit 0
    /// (the session is there) and logs every argv; an over-length `claude_cmd`
    /// makes the start line fail after `new-session`. No real tmux runs.
    // #10748: the spawn guard reads process-global `$HOME`; serial with the
    // tests that redirect it.
    #[serial_test::serial]
    #[test]
    fn a_failed_start_keeps_a_session_that_was_there_13643() {
        use crate::core::tmux::with_tmux_binary;

        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("argv.log");
        let bin = dir.path().join("tmux");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        );
        trusty_common::exec_stub::write_executable(&bin, script).expect("stub tmux");
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let oversized = "x".repeat(crate::core::tmux::MAX_PANE_COMMAND_BYTES + 1);
        let result = rt.block_on(with_tmux_binary(bin, async {
            TmuxBackend::new(
                ControlSessionId::new("proj", 2),
                "/tmp",
                None,
                None,
                oversized,
                100,
            )
        }));
        assert!(result.is_err(), "an over-length start line must be an Err");

        let argv = std::fs::read_to_string(&log).expect("argv log");
        assert!(
            argv.contains("has-session -t =tm_proj_2"),
            "probe ran: {argv}"
        );
        assert!(argv.contains("new-session"), "create ran: {argv}");
        assert!(
            !argv.contains("kill-session"),
            "a session that was there must survive a failed start: {argv}"
        );
    }

    /// A `prompt_file` with shell metacharacters is rendered inert (quoted) at
    /// the sink, independent of any HTTP-boundary validation (#6197).
    ///
    /// Why (defense in depth): the HTTP validator and this sink each stop the
    /// injection on their own. This test exercises the SINK — the exact
    /// `cmd_str` construction `TmuxBackend::new` uses — so a future validator
    /// loosening cannot silently reopen injection.
    #[test]
    fn build_claude_command_quotes_metacharacters() {
        let injection = std::path::Path::new("/tmp/x; touch /tmp/PWNED; #");
        let cmd = build_claude_command("claude", Some(injection), None).expect("quotable");
        // Exact match: the whole malicious path is inside a single-quoted span,
        // so the `;` and `#` cannot terminate the command or start a new one.
        // Expected is assembled from parts so this test file carries no literal
        // launch line (see `every_claude_launch_site_in_the_crate_is_allowlisted`).
        let expected = [
            "claude",
            "--append-system-prompt-file",
            "'/tmp/x; touch /tmp/PWNED; #'",
        ]
        .join(" ");
        assert_eq!(cmd, expected, "metacharacters must be single-quoted");
    }

    /// `claude_cmd` is also quoted at the sink, so metacharacters in it are inert
    /// even though the HTTP validator restricts it (#6197 MEDIUM).
    #[test]
    fn build_claude_command_quotes_claude_cmd() {
        let cmd = build_claude_command("claude; rm -rf /", None, None).expect("quotable");
        assert!(
            cmd.contains("'claude; rm -rf /'"),
            "claude_cmd metacharacters must be single-quoted, got: {cmd}"
        );
    }

    /// The plain path (no metacharacters) round-trips to a runnable command line.
    #[test]
    fn build_claude_command_plain() {
        assert_eq!(
            build_claude_command("claude", None, None).unwrap(),
            "claude"
        );
        let pf = "/tmp/p.txt";
        let cmd = build_claude_command("claude", Some(std::path::Path::new(pf)), None).unwrap();
        // Expected assembled from parts so no literal launch line lives here.
        let expected = ["claude", "--append-system-prompt-file", pf].join(" ");
        assert_eq!(cmd, expected);
    }

    /// #12077 part 4c (Q3): the worker's body rides as one quoted
    /// `--settings` operand, after the prompt file.
    #[test]
    fn build_claude_command_carries_the_settings_body_12077() {
        let body = std::path::Path::new("/tmp/session settings/abc.json");
        let cmd = build_claude_command("claude", None, Some(body)).unwrap();
        // Expected assembled from parts so no literal launch line lives here.
        let expected = ["claude", "--settings", "'/tmp/session settings/abc.json'"].join(" ");
        assert_eq!(cmd, expected);
    }

    /// #8405: the backend's pane line carries the renderer its config root
    /// decides, both directions, ahead of the still-quoted command.
    #[test]
    fn pane_claude_line_follows_the_configured_renderer() {
        for (alternate_screen, want) in [
            (true, " CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=0 "),
            (false, " CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1 "),
        ] {
            let root = tempfile::tempdir().expect("tempdir");
            std::fs::write(
                root.path().join("config.yaml"),
                format!("tmux:\n  alternate_screen: {alternate_screen}\n"),
            )
            .expect("write config");
            let line = pane_claude_line(Some(root.path()), "claude; rm -rf /", None, None)
                .expect("quotable");
            assert!(line.starts_with("env "), "an `env` prefix: {line}");
            assert!(line.contains(want), "want {want:?}: {line}");
            assert!(line.ends_with("'claude; rm -rf /'"), "still quoted: {line}");
        }
    }

    /// #8453: the pane inherits the tmux server's environment, which carries a
    /// supervisor's `TRUSTY_MPM_SESSION_PROFILE` when that session started the
    /// server. The line must unset it so the child has no launch stamp of its
    /// own and the guard treats it as a PM. The name is hard-coded so an
    /// emptied scrub list cannot make this pass.
    #[test]
    fn pane_claude_line_never_passes_on_the_profile_stamp() {
        let line = pane_claude_line(None, "claude", None, None).expect("quotable");
        let unset = crate::core::claude_env_scrub::parse_env_unset_vars(&line);
        assert!(
            unset.contains(&"TRUSTY_MPM_SESSION_PROFILE"),
            "the control-plane pane line must unset the profile stamp: {line}"
        );
    }
}

#[cfg(test)]
#[path = "tmux_inject_tests.rs"]
mod inject_tests;
