//! The tmux server a CLI launch starts its PM on (#10101, slice G).
//!
//! Why: `tm launch`, `tm connect` and the in-place `tm session start` create
//! the PM's tmux session themselves. A fresh PM belongs on its workspace's own
//! server (#8928 owner ruling, 2026-09-30), the one the daemon's create path
//! picks, and every later tmux call for it must reach that server: the
//! default server can hold an unrelated session with the same name.
//! What: [`LaunchHost`] is the chosen server and its socket, with the tmux
//! calls a launch makes on it; [`settle_claim`] acts on the shared name rule
//! (`trusty_mpm::client::http_client::launch_claim`, #10101 D3c);
//! [`LaunchSessionGuard`] kills a half-launched session on its server.
//! Test: `launch_host_tests.rs`.

use std::path::{Path, PathBuf};

use trusty_mpm::client::DaemonClient;
// #10101 D3c: the name rule and the rollback live in the library, shared with
// the TUI `/connect` path.
pub(crate) use trusty_mpm::client::http_client::launch_claim::{LaunchClaim, Registered};
use trusty_mpm::core::tmux::{TmuxCommand, resolve_tmux_binary_or_bare, run_tmux_on};

use crate::commands::launch_handoff::Handoff;

/// The tmux server one CLI launch creates its PM on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LaunchHost {
    /// The `-L` server name; `None` is the default server.
    server: Option<String>,
    /// That server's socket, stored on the registration; `None` with `server`.
    socket: Option<PathBuf>,
}

impl LaunchHost {
    /// The server a fresh PM at `workspace` launches on: the daemon's rule,
    /// [`trusty_mpm::session_manager::launch_server::cli_launch_server`]
    /// (the default server unless `TM_WORKSPACE_TMUX=1`).
    /// Test: `a_cli_host_is_the_workspace_server`.
    pub(crate) fn for_workspace(workspace: &Path) -> Self {
        match trusty_mpm::session_manager::launch_server::cli_launch_server(workspace) {
            Some((server, socket)) => Self {
                server: Some(server),
                socket: Some(socket),
            },
            None => Self::default(),
        }
    }

    /// The server a registered session lives on, from its stored `socket`.
    ///
    /// # Errors
    ///
    /// The socket names no server in this process's socket directory, so its
    /// server cannot be reached; the default server is never used instead.
    ///
    /// Test: `a_row_socket_routes_to_its_server`.
    pub(crate) fn of_socket(socket: Option<&Path>) -> anyhow::Result<Self> {
        let dir = trusty_mpm::core::tmux_server::ambient_socket_dir();
        let server = trusty_mpm::core::tmux_server::server_of_socket(socket, &dir)
            .map_err(|e| anyhow::anyhow!(e))?;
        Ok(Self {
            server,
            socket: socket.map(Path::to_path_buf),
        })
    }

    /// The server that holds session `name` now, as `tmux attach` finds it.
    ///
    /// # Errors
    ///
    /// tmux cannot be listed, or no single server holds `name`.
    pub(crate) fn holding(name: &str) -> anyhow::Result<Self> {
        let socket = crate::commands::tmux_attach_server::target_socket(name)?;
        Self::of_socket(Some(&socket))
    }

    /// The `-L` server name; `None` is the default server.
    pub(crate) fn server(&self) -> Option<&str> {
        self.server.as_deref()
    }

    /// The socket the registration records; `None` is the default server.
    pub(crate) fn socket(&self) -> Option<&Path> {
        self.socket.as_deref()
    }

    /// The server, as an operator reads it in an error.
    pub(crate) fn describe(&self) -> String {
        match &self.server {
            Some(server) => format!("tmux server {server}"),
            None => "the default tmux server".to_owned(),
        }
    }

    /// Create detached session `name` in `workdir` on this server, through
    /// the crate's one creation choke point (#2398): with `-A` as before, or
    /// exclusively for an `architect` launch, so a session someone else made
    /// after the probe fails the create instead of receiving the launch
    /// (#11270).
    ///
    /// What: an unverified scrollback limit is a printed warning (#3386).
    ///
    /// # Errors
    ///
    /// tmux could not run or `new-session` failed; the error names the server.
    ///
    /// Test: `a_cli_create_reaches_the_workspace_server_only`,
    /// `an_architect_create_never_attaches_11270`.
    pub(crate) fn create_for(
        &self,
        name: &str,
        workdir: &str,
        architect: bool,
    ) -> anyhow::Result<()> {
        let outcome = trusty_mpm::core::tmux::create_managed_session_on(
            None,
            self.server(),
            name,
            Some(workdir),
            !architect,
        );
        let outcome = match outcome {
            Ok(o) if o.output.status.success() => o,
            Ok(o) => anyhow::bail!(
                "failed to create tmux session {name} in {workdir} on {}: {}",
                self.describe(),
                String::from_utf8_lossy(&o.output.stderr).trim()
            ),
            Err(e) => anyhow::bail!(
                "failed to create tmux session {name} in {workdir} on {}: {e}",
                self.describe()
            ),
        };
        if !outcome.options_verified {
            eprintln!(
                "warning: tmux scrollback limit could not be verified for session {name} — \
                 the pane may be capped at tmux's factory 2000-line history-limit instead of \
                 the configured value; see issue #3386"
            );
        }
        Ok(())
    }

    /// Refuse an Architect `spec` when session `name` is already running here.
    ///
    /// Why (#11270): `create` attaches to a running session and the launch
    /// typed into it could not be bound, so the Architect ran unbound.
    /// What: [`Self::has_session`], then
    /// [`trusty_mpm::runtime::architect_bind::refuse_reused`] for the spec's
    /// stamp; `Ok` for a fresh session or a non-Architect spec.
    /// Test: `a_running_session_refuses_only_an_architect_and_types_nothing_11270`,
    /// `an_architect_launch_into_a_running_session_is_refused_11270`.
    pub(crate) fn refuse_running_architect(
        &self,
        name: &str,
        spec: &trusty_mpm::runtime::launch_spec::LaunchSpec,
    ) -> anyhow::Result<()> {
        use trusty_mpm::runtime::architect_bind::{refuse_reused, spec_is_architect};
        if !self.has_session(name) {
            return Ok(());
        }
        refuse_reused(spec_is_architect(spec), name).map_err(anyhow::Error::msg)
    }

    /// Whether session `name` exists on this server.
    /// Test: `a_cli_create_reaches_the_workspace_server_only`.
    pub(crate) fn has_session(&self, name: &str) -> bool {
        let cmd = TmuxCommand::HasSession {
            name: name.to_owned(),
        };
        run_tmux_on(&resolve_tmux_binary_or_bare(), self.server(), &cmd)
            .is_ok_and(|o| o.status.success())
    }

    /// Kill session `name` on this server, best-effort.
    /// Test: `a_dropped_guard_kills_on_its_own_server`.
    pub(crate) fn kill(&self, name: &str) {
        let _ = self.try_kill(name);
    }

    /// [`Self::kill`], saying why the session may still run.
    pub(crate) fn try_kill(&self, name: &str) -> Result<(), String> {
        let cmd = TmuxCommand::KillSession {
            name: name.to_owned(),
        };
        let out = run_tmux_on(&resolve_tmux_binary_or_bare(), self.server(), &cmd)
            .map_err(|e| format!("cannot run tmux: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }

    /// Start `claude` from `spec` in session `name`, which this launch
    /// created, and bind an Architect it started (#8878, #11270).
    ///
    /// Why (#11270): `tm launch`, `tm connect` and `tm session start` warned
    /// and exited 0 when a fresh Architect could not be bound, and it kept
    /// running unbound.
    /// What: [`Self::start_claude_at`] under the process home's `~/.trusty-mpm`.
    /// Test: `a_fresh_cli_architect_left_unbound_is_killed_and_errors_11270`.
    pub(crate) fn start_claude(
        &self,
        name: &str,
        spec: &trusty_mpm::runtime::launch_spec::LaunchSpec,
        spec_dir: &Path,
    ) -> anyhow::Result<()> {
        let root = trusty_mpm::runtime::architect_bind::home_root();
        self.start_claude_at(root.as_deref(), name, spec, spec_dir)
    }

    /// [`Self::start_claude`] under the named `root` (test seam).
    ///
    /// What: [`trusty_mpm::runtime::cli_launch::send_spec_launch_at`] on this
    /// server, then [`trusty_mpm::runtime::architect_bind::require_bound`],
    /// which kills session `name` when its Architect is not bound.
    ///
    /// # Errors
    ///
    /// The launch could not be typed, or an Architect was not bound (the
    /// session is then killed and the error names `tm fleet relaunch`).
    pub(crate) fn start_claude_at(
        &self,
        root: Option<&Path>,
        name: &str,
        spec: &trusty_mpm::runtime::launch_spec::LaunchSpec,
        spec_dir: &Path,
    ) -> anyhow::Result<()> {
        let binding = trusty_mpm::runtime::cli_launch::send_spec_launch_at(
            root,
            self.server(),
            name,
            spec,
            spec_dir,
        )
        .map_err(|e| {
            anyhow::anyhow!(
                "tmux session {name} created but failed to start claude: {e} (report this with \
                 `tm doctor` output)"
            )
        })?;
        // #11270: an unbound fresh Architect is stopped and is an error.
        trusty_mpm::runtime::architect_bind::require_bound(binding, name, || self.try_kill(name))
            .map(drop)
            .map_err(anyhow::Error::msg)
    }

    /// The `claude` pid in session `name` on this server, retried as
    /// [`trusty_mpm::core::process::find_claude_pid_in_tmux_on`] does.
    pub(crate) fn claude_pid(&self, name: &str) -> Option<u32> {
        trusty_mpm::core::process::find_claude_pid_in_tmux_on(
            self.server(),
            name,
            10,
            std::time::Duration::from_millis(500),
        )
    }

    /// Stdout of one tmux `argv` on this server, on a zero exit.
    pub(crate) fn stdout(&self, argv: &[String]) -> Option<String> {
        let argv = trusty_mpm::core::tmux_server::server_argv(self.server(), argv.to_vec());
        let output = trusty_mpm::core::tmux::run_tmux_argv(&argv).ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Register `tm launch`'s session `requested` (the POST `body`) with the
/// daemon, after refusing an Architect `spec` whose session already runs.
///
/// Why (#11270): the refusal ran after `POST /sessions`, which always adds a
/// record, so each refused launch left a duplicate record pointing at the
/// running session, and a `DELETE` of it would kill that session.
/// What: [`LaunchHost::refuse_running_architect`] for `requested`, then
/// `POST /sessions`; the registered name (or `requested`) and id.
///
/// # Errors
///
/// The refusal, or a daemon that rejected or could not take the
/// registration (#10101 D3c); nothing was launched in either case.
///
/// Test: `an_architect_launch_into_a_running_session_registers_nothing_11270`.
pub(crate) async fn register_launch(
    daemon: &DaemonClient,
    host: &LaunchHost,
    requested: &str,
    body: serde_json::Value,
    spec: &trusty_mpm::runtime::launch_spec::LaunchSpec,
) -> anyhow::Result<(String, Option<trusty_mpm::core::session::SessionId>)> {
    #[derive(serde::Deserialize)]
    struct Body {
        #[serde(default)]
        name: String,
        /// The registered session's id; `None` when the daemon is unreachable.
        id: Option<trusty_mpm::core::session::SessionId>,
    }
    host.refuse_running_architect(requested, spec)?;
    match daemon.post("/sessions").json(&body).send().await {
        Ok(resp) => match resp.error_for_status() {
            Ok(resp) => match resp.json::<Body>().await {
                Ok(body) if !body.name.is_empty() => Ok((body.name, body.id)),
                Ok(body) => Ok((requested.to_owned(), body.id)),
                _ => Ok((requested.to_owned(), None)),
            },
            // #10101: D3c — a launch the daemon did not register never runs.
            Err(err) => anyhow::bail!(
                "the daemon rejected the registration of session {requested}: {err}; \
                 nothing was launched"
            ),
        },
        Err(err) => anyhow::bail!(
            "the daemon could not be reached to register session {requested} ({err}); \
             nothing was launched"
        ),
    }
}

/// RAII guard that kills a tmux session on drop unless explicitly disarmed.
///
/// Why: `launch()` and `connect()` create real tmux sessions; if any step after
/// creation fails (e.g. `send-keys` error, or `attach-session` failing because
/// there is no TTY available — which is always the case in integration tests),
/// the session would otherwise be permanently orphaned (#1815). #10101: the
/// kill goes to the server the session was created on.
/// What: on `drop` while armed, [`LaunchHost::kill`]s the session (errors
/// ignored: it may already be gone). `disarm` turns `drop` into a no-op; call
/// it once the session is handed over so it persists for re-attachment.
/// Test: `a_dropped_guard_kills_on_its_own_server`.
pub(crate) struct LaunchSessionGuard {
    host: LaunchHost,
    name: String,
    armed: bool,
}

impl LaunchSessionGuard {
    /// An armed guard owning session `name` on `host`.
    pub(crate) fn new(host: &LaunchHost, name: impl Into<String>) -> Self {
        Self {
            host: host.clone(),
            name: name.into(),
            armed: true,
        }
    }

    /// Transfer ownership away: `drop` becomes a no-op. Idempotent.
    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for LaunchSessionGuard {
    /// Reaps the session when still armed; never panics.
    fn drop(&mut self) {
        if self.armed {
            self.host.kill(&self.name);
        }
    }
}

/// Hand over what [`DaemonClient::claim_launch_name`] answered, or report
/// that the caller launches fresh (#10101 D3c).
///
/// Why: `tm launch`, `tm connect` and the in-place `tm session start` share
/// one rule (the claim) and one way to act on it. A `Stopped`/`Errored`
/// managed holder is resumed (owner ruling 2026-11-08 17:41Z), never
/// launched over; a running legacy session of this directory is handed
/// over, never registered again or typed into.
/// What: [`LaunchClaim::Free`] answers `Ok(false)`: the caller launches.
/// [`LaunchClaim::Resume`] resumes the record through the daemon's resume
/// route (the one `tm session resume` uses), so it keeps its id and its
/// server, then hands it over. [`LaunchClaim::Running`] hands over the
/// running session on its server. `handoff` `None` (the in-place start)
/// prints one line instead. Both answer `Ok(true)`. #12839: a stopped
/// `supervisor` record, which the daemon's resume route refuses, is brought
/// up by `tm fleet relaunch` ([`crate::commands::fleet::resume_architect`])
/// and answers `Ok(true)` with no handover.
///
/// # Errors
///
/// The resume failed (nothing was created or registered here), the
/// Architect relaunch failed, or the handover failed.
///
/// Test: `a_stopped_holder_is_resumed_not_launched_10101`,
/// `a_failed_resume_reports_and_creates_nothing_10101`,
/// `a_stopped_architect_record_is_relaunched_not_resumed_12839`.
pub(crate) async fn settle_claim(
    daemon: &DaemonClient,
    claim: LaunchClaim,
    workdir: &str,
    handoff: Option<Handoff>,
) -> anyhow::Result<bool> {
    let architect = crate::commands::fleet::resume_architect;
    settle_claim_with(daemon, claim, workdir, handoff, architect).await
}

/// [`settle_claim`] with the Architect relaunch named, so a test reaches no
/// tmux server (#12839).
pub(crate) async fn settle_claim_with(
    daemon: &DaemonClient,
    claim: LaunchClaim,
    workdir: &str,
    handoff: Option<Handoff>,
    architect: fn(String, String) -> crate::commands::fleet::ArchitectFuture,
) -> anyhow::Result<bool> {
    let (name, socket) = match claim {
        LaunchClaim::Free => return Ok(false),
        // #12839: ruling D86 — the daemon refuses to resume a `supervisor`
        // record (`refuse_protected`); `tm fleet relaunch` starts the
        // Architect and re-registers that same record.
        LaunchClaim::Resume(holder)
            if holder.kind == Some(trusty_mpm::session_manager::SessionKind::Architect) =>
        {
            eprintln!(
                "tm: tmux session name {} is held by the stopped Architect record {}; starting \
                 the Architect as `tm fleet relaunch --dir {workdir}` does",
                holder.name, holder.id
            );
            architect(workdir.to_owned(), holder.name.clone()).await?;
            return Ok(true);
        }
        LaunchClaim::Resume(holder) => {
            eprintln!(
                "tm: tmux session name {} is held by managed session {} ({}); resuming it \
                 instead of launching a new one",
                holder.name,
                holder.id,
                holder.persisted_state.as_deref().unwrap_or(&holder.state)
            );
            let resumed =
                crate::commands::guided_resume::restart_via_daemon(daemon, &holder).await?;
            if handoff.is_none() {
                println!(
                    "resumed {} ({}) [{}]",
                    resumed.name, resumed.id, resumed.state
                );
                return Ok(true);
            }
            (resumed.name, None)
        }
        LaunchClaim::Running { name, socket } => {
            if handoff.is_none() {
                println!("session {name} is already running; left in place");
                return Ok(true);
            }
            (name, Some(socket))
        }
    };
    let Some(handoff) = handoff else {
        return Ok(true);
    };
    handoff.announce_reconnect(workdir, &name);
    // Only a detached handover reads the pane through the host.
    let host = match (handoff, socket) {
        (Handoff::Attach, _) => LaunchHost::default(),
        (Handoff::Detach, Some(socket)) => LaunchHost::of_socket(socket.as_deref())?,
        (Handoff::Detach, None) => LaunchHost::holding(&name)?,
    };
    handoff.hand_over(&host, &name)?;
    Ok(true)
}

#[cfg(test)]
#[path = "launch_host_tests.rs"]
mod tests;
