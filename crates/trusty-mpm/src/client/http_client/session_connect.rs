//! Session launch and connect methods for [`DaemonClient`].
//!
//! Why: `launch_session` and `connect_session` are the two largest methods on
//! [`DaemonClient`] (~170 SLOC combined) and are cohesive enough to live
//! together — both POST a session registration to the daemon then drive tmux to
//! create or attach the actual shell. Isolating them here keeps `mod.rs` under
//! the 500-SLOC production cap while preserving the logical grouping.
//! What: a second `impl DaemonClient` block containing only the two session-
//! lifecycle entry-point methods.
//! Test: `launch_session_errors_when_daemon_unreachable`,
//! `connect_session_errors_when_daemon_unreachable` in `tests.rs`.

use super::DaemonClient;

impl DaemonClient {
    /// Launch a fresh Claude Code session in `workdir`.
    ///
    /// Why: the TUI's `/connect <dir>` command is the single entry point for
    /// "connect to or launch a session for a project" — when no session exists
    /// for a directory it must start one, mirroring `tm session start`. A
    /// trusty-mpm session is always the `claude` (Claude Code) CLI, never
    /// `claude-mpm`; the trusty-mpm behaviour comes from the custom instructions
    /// (deployed agents + project `CLAUDE.md`) prepared before launch.
    /// What: probes `GET /health`, runs
    /// [`crate::core::session_launch::prepare_session`] (deploy agents + merge
    /// `CLAUDE.md`), builds the `claude` line, POSTs `{project, project_path, name, tmux_socket}`
    /// to `/sessions`, then creates a detached tmux session via
    /// `tmux new-session` and starts `claude` in it via `tmux send-keys`.
    /// Returns the daemon-assigned tmux session name. The daemon only registers
    /// session state; the prep and launch (tmux + process) are owned by the
    /// client, exactly as the CLI does it. #8719: an unreachable daemon fails
    /// the probe before prep writes anything, and a fatal prep failure returns
    /// before the POST; only a tmux failure follows the registration. #10101
    /// D3c: the CLI's name rule runs before prep (a `Stopped`/`Errored` holder
    /// is resumed, a live holder refuses), and the PM lands on its workspace
    /// server through [`Self::start_on_workspace_server`]. #12048: a malformed
    /// `install.toml` refuses before prep. #13351: the user tier is bounded by
    /// the sandbox, and an unknown sandbox dir or a home write that would leave
    /// it refuses before the probe; in a sandbox the home prep deploys under is
    /// `<sandbox>/home`, with its config dir inside the sandbox dir.
    /// Test: `launch_session_errors_when_daemon_unreachable`,
    /// `launch_session_writes_nothing_when_daemon_unreachable`,
    /// `launch_session_prepares_under_the_pinned_home_before_tmux`,
    /// `launch_session_writes_the_user_tier_under_the_config_dir_9999`,
    /// `launch_session_deploys_under_the_config_dir_launch_reads_12048`,
    /// `launch_session_refuses_a_malformed_install_toml_12048`,
    /// `launch_session_in_a_sandbox_leaves_the_live_config_dir_byte_identical_13351`,
    /// `a_sandboxed_launch_deploys_nothing_under_the_real_home_13351`,
    /// `a_launch_with_an_unknown_sandbox_dir_refuses_before_any_daemon_call_13351`,
    /// `a_sandbox_claude_config_that_links_out_refuses_before_any_daemon_call_13351`,
    /// `launch_session_bare_shape_in_a_checkout_is_refused`.
    pub async fn launch_session(&self, workdir: &str) -> anyhow::Result<String> {
        crate::core::harness_root::refuse_bare_shape_in_a_checkout(std::path::Path::new(workdir))?;
        // #8405: the operator's config decides the renderer (see `client_claude_spec`).
        let config_root = crate::core::alt_screen::operator_config_root();
        // #13351: in a sandbox, `<sandbox>/home` (what `sandbox_launch_home`
        // answers), never the caller's real home. Both sandbox refusals come
        // before the name rule, which can resume a stopped session.
        let refuse = |why: String| anyhow::anyhow!("refusing to launch: {why}");
        let launch_home = self
            .scope()
            .launch_home(self.home.clone())
            .map_err(refuse)?;
        // #9999: the user tier `CLAUDE_CONFIG_DIR` names, unless a test pinned the home.
        let config_dir = self.launch_config_dir().map_err(refuse)?;
        // #8719: probe first, so an unreachable daemon fails the launch before
        // prep writes anything to the project or the home.
        self.get("/health").send().await?.error_for_status()?;
        // #10101: D3c — the CLI's name rule, before prep writes anything.
        let dir = std::path::Path::new(workdir);
        if let Some(name) = self.settle_claim(dir).await? {
            return Ok(name);
        }

        // Prepare the custom instructions Claude Code reads at startup: deploy
        // composed agents to `~/.claude/agents/` and merge the project
        // `CLAUDE.md`. Most prep failures are logged but not fatal (#2149) —
        // the session can still launch with whatever instructions already exist
        // on disk. The exception is #4752's compiled-prompt write.
        // #8545: under the pinned home when a test set one; else the process home.
        let home = launch_home.clone().or_else(dirs::home_dir);
        // #12048: `under` ignored `install.toml` `config_dir`; launch honours it.
        // #12048: a malformed `install.toml` refuses before prep deploys anything.
        let fw = crate::core::paths::FrameworkPaths::try_for_home(home.as_deref())
            .map_err(|err| anyhow::anyhow!("refusing to deploy the framework: {err}"))?;
        let native = crate::core::output_style::claude_supports_native_output_style();
        let prep = crate::core::session_launch::prepare_session_with_home_in(
            &fw,
            dir,
            None,
            native,
            home.as_deref(),
            config_dir.as_deref(),
        );
        match prep {
            Ok(report) => {
                // Issue #2149: a roster-deploy failure no longer aborts
                // preparation — surface it loudly rather than let it hide.
                // #6649 folded the asset-hygiene lines in beside them, through
                // the one shared reporter.
                crate::core::session_launch::log_prep_findings(
                    &report.roster_errors,
                    &report.asset_notices,
                    crate::core::session_launch::PrepScope {
                        kind: "connect",
                        session: None,
                        dir: std::path::Path::new(workdir),
                    },
                );
            }
            // #4752: fatal — refuse the launch rather than start a session
            // whose compiled instructions could not be written.
            Err(err) if err.is_fatal() => {
                anyhow::bail!("{err}");
            }
            Err(err) => {
                tracing::warn!(%err, "session pre-launch preparation failed");
            }
        }

        // Build the combined `--append-system-prompt` text (claude-mpm PM
        // instructions + trusty tool-priority block), resolved *for this project
        // directory* so override files under `<workdir>/.trusty-mpm/` take effect
        // (issue #381). Write it to a temp file and pass it via
        // `--append-system-prompt-file` so every launched `claude` is a properly
        // configured PM instance while preserving Claude Code's built-in tool use
        // instructions. The temp file persists because `claude` reads it at
        // startup; it lives in `/tmp` and is superseded by the next launch — no
        // explicit cleanup is performed.
        // #8286: a prompt that cannot be written refuses the launch; no bare claude.
        // #12077: the `--settings` body lands under the home prep ran under.
        let claude_spec = client_prompt_spec(
            &std::env::temp_dir(),
            workdir,
            config_root.as_deref(),
            // #13351: the sandbox home in a sandbox; else the pinned home, if any.
            launch_home.as_deref(),
            "launch",
        )?;

        // #8719: register only once prep and the line are ready, so the
        // POST-to-tmux window holds nothing that can fail slowly.
        self.start_on_workspace_server("/sessions", workdir, &claude_spec)
            .await
    }

    /// The user-tier config dir `launch_session` prepares under (#9999, #13351).
    ///
    /// Why: #13351 — the TUI `/launch` passed the caller's raw
    /// `CLAUDE_CONFIG_DIR`, so a sandboxed launch wrote the operator's live
    /// `.claude.json` and could rewrite the live `settings.json`.
    /// What: a pinned home takes the pinned config dir as its
    /// `CLAUDE_CONFIG_DIR`; otherwise the process home and `CLAUDE_CONFIG_DIR`.
    /// Either goes through
    /// [`crate::core::session_launch::config_dir_for_home_in`] under the
    /// pinned or ambient [`crate::core::launch_home::SandboxScope`]; outside a
    /// sandbox the answer is unchanged. `Err` for an unknown sandbox dir.
    /// Test: `launch_session_in_a_sandbox_leaves_the_live_config_dir_byte_identical_13351`.
    fn launch_config_dir(&self) -> Result<Option<std::path::PathBuf>, String> {
        let scope = self.scope();
        let (home, ambient) = match self.home.as_deref() {
            Some(home) => (Some(home.to_path_buf()), self.claude_config_dir.clone()),
            None => (
                dirs::home_dir(),
                crate::core::session_record::claude_config_dir_override(),
            ),
        };
        let home = home.as_deref();
        crate::core::session_launch::config_dir_for_home_in(home, home, ambient, &scope)
    }

    /// The pinned sandbox scope, else this process's (#13351).
    fn scope(&self) -> crate::core::launch_home::SandboxScope {
        self.sandbox_scope
            .clone()
            .unwrap_or_else(crate::core::launch_home::sandbox_scope)
    }

    /// Connect to — or start — a Claude Code session in `workdir` *without*
    /// running the framework-deployment sequence.
    ///
    /// Why: `tm connect` is the lightweight sibling of `launch_session`. Where
    /// `launch_session` first runs
    /// [`crate::core::session_launch::prepare_session`] to deploy
    /// instructions, agents, and skills into the project, `connect` deliberately
    /// skips all of that — it assumes the framework is already deployed (or that
    /// the operator does not want it touched) and only wants the daemon to know
    /// about the session and the tmux host to be running.
    /// What: POSTs `{project, project_path, name, tmux_socket}` to `/api/v1/sessions/connect`, then
    /// runs `tmux new-session -A` (idempotent — creates the session when absent,
    /// no-ops when it already exists). When the session is freshly created it
    /// starts `claude` in it via `tmux send-keys`; an already-running session is
    /// left untouched. The system-prompt file is still built and passed so a
    /// freshly-started `claude` is a configured PM — that is prompt composition,
    /// not artifact deployment. Returns the daemon-assigned tmux session name.
    /// #10101 D3c: the same name rule and workspace server as `launch_session`.
    /// #13351: in a sandbox the `--settings` body lands inside the sandbox dir;
    /// an unknown sandbox dir, or a path that leads out, refuses before any write.
    /// Test: `connect_session_errors_when_daemon_unreachable`,
    /// `the_tui_connect_launches_on_the_workspace_server_10101`,
    /// `a_live_legacy_record_refuses_the_launch_10101`,
    /// `the_tui_resumes_a_stopped_holder_10101`,
    /// `a_sandboxed_connect_writes_nothing_under_the_real_home_13351`,
    /// `a_connect_with_an_unknown_sandbox_dir_refuses_before_any_write_13351`,
    /// `a_sandboxed_connect_writes_nothing_to_a_config_dir_outside_13351`,
    /// `connect_session_bare_shape_in_a_checkout_is_refused`.
    pub async fn connect_session(&self, workdir: &str) -> anyhow::Result<String> {
        crate::core::harness_root::refuse_bare_shape_in_a_checkout(std::path::Path::new(workdir))?;
        // #8405: the operator's config decides the renderer (see `client_claude_spec`).
        let config_root = crate::core::alt_screen::operator_config_root();
        // #13351: the `--settings` body lands inside the sandbox dir, as
        // `/launch`'s does; the sandbox refusals come first.
        let launch_home = self
            .scope()
            .launch_home(self.home.clone())
            .map_err(|why| anyhow::anyhow!("refusing to connect: {why}"))?;
        // Build the `--append-system-prompt` text so a freshly-started `claude`
        // is a configured PM, resolved *for this project directory* so override
        // files under `<workdir>/.trusty-mpm/` take effect (issue #381). This is
        // prompt composition from bundled assets + project overrides, not
        // deployment of agents/skills/hooks into the project — `connect` only
        // skips the latter (`prepare_session`). #8286: written BEFORE the daemon
        // POST, so a prompt that cannot be written refuses with nothing registered.
        // #12077: the `--settings` body lands under the pinned home, if any.
        let claude_spec = client_prompt_spec(
            &std::env::temp_dir(),
            workdir,
            config_root.as_deref(),
            // #13351: the sandbox home in a sandbox; else the pinned home, if any.
            launch_home.as_deref(),
            "connect",
        )?;
        // #10101: D3c — the CLI's name rule, after the #10459 floor check.
        if let Some(name) = self.settle_claim(std::path::Path::new(workdir)).await? {
            return Ok(name);
        }
        self.start_on_workspace_server("/api/v1/sessions/connect", workdir, &claude_spec)
            .await
    }

    /// Act on the CLI's name rule for a TUI launch in `dir` (#10101 D3c).
    ///
    /// What: [`DaemonClient::claim_launch_name`] for `dir`'s session name. A
    /// `Stopped`/`Errored` holder is resumed through the daemon's resume
    /// route and its name answered; this directory's running legacy session
    /// answers its name, untouched; `None` means launch fresh.
    ///
    /// # Errors
    ///
    /// The daemon cannot be read, a live record holds the name, or the
    /// resume failed or left the record errored.
    async fn settle_claim(&self, dir: &std::path::Path) -> anyhow::Result<Option<String>> {
        use super::launch_claim::LaunchClaim;
        let name = crate::core::names::name_from_dir(dir);
        match self.claim_launch_name(&name, dir).await? {
            LaunchClaim::Free => Ok(None),
            LaunchClaim::Running { name, .. } => Ok(Some(name)),
            LaunchClaim::Resume(holder) => {
                let resumed = self.resume_managed_session(&holder.id).await?;
                if resumed.state == "errored" {
                    anyhow::bail!(
                        "session {} ({}) could not be resumed: the daemon left it errored",
                        resumed.name,
                        resumed.id
                    );
                }
                Ok(Some(resumed.name))
            }
        }
    }

    /// Register a fresh PM for `workdir` through `route`, then create its
    /// tmux session on the workspace server and start `claude` (#10101).
    ///
    /// Why: the TUI `/connect` and `/launch` paths launch where the CLI does,
    /// by the same rule ([`crate::session_manager::launch_server::cli_launch_server`]),
    /// and never type into a session they did not create.
    /// What: POSTs `{project, project_path, name, tmux_socket}`; probes
    /// `has-session` on the server; creates (`-A`) there; starts `claude`
    /// only in a session it created. A failure after the registration kills
    /// a session it created and removes the registration ([`super::launch_claim::Registered`]).
    /// Returns the registered tmux name.
    /// Test: `the_tui_connect_launches_on_the_workspace_server_10101`,
    /// `the_tui_launch_never_types_into_a_session_it_did_not_create_10101`,
    /// `a_failed_tui_create_removes_the_registration_10101`.
    async fn start_on_workspace_server(
        &self,
        route: &str,
        workdir: &str,
        spec: &crate::runtime::launch_spec::LaunchSpec,
    ) -> anyhow::Result<String> {
        let dir = std::path::Path::new(workdir);
        let host = crate::session_manager::launch_server::cli_launch_server(dir);
        let server = host.as_ref().map(|(server, _)| server.as_str());
        let has_session = |name: &str| {
            let probe = crate::core::tmux::TmuxCommand::HasSession {
                name: name.to_owned(),
            };
            crate::core::tmux::run_tmux_on(
                &crate::core::tmux::resolve_tmux_binary_or_bare(),
                server,
                &probe,
            )
            .is_ok_and(|o| o.status.success())
        };
        // #11270: an Architect into a running session is refused before the
        // registration, and is created exclusively below.
        let architect = crate::runtime::architect_bind::spec_is_architect(spec);
        let requested = crate::core::names::name_from_dir(dir);
        if has_session(&requested) {
            crate::runtime::architect_bind::refuse_reused(architect, &requested)
                .map_err(anyhow::Error::msg)?;
        }
        #[derive(serde::Deserialize)]
        struct Body {
            #[serde(default)]
            name: String,
            id: Option<crate::core::session::SessionId>,
        }
        let body: Body = self
            .post(route)
            .json(&serde_json::json!({
                "project": workdir,
                "project_path": workdir,
                "name": requested,
                "tmux_socket": host.as_ref().map(|(_, socket)| socket),
            }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let name = body.name;
        let already_running = has_session(&name);
        // A registration for a session that already ran is kept, as in `tm connect`.
        let registered =
            super::launch_claim::Registered::new(self, body.id.filter(|_| !already_running));
        // #2398: the crate's single session-creation choke point.
        // #11270: an Architect never attaches to a session it did not make.
        let idempotent = !architect || already_running;
        match crate::core::tmux::create_managed_session_on(
            None,
            server,
            &name,
            Some(workdir),
            idempotent,
        ) {
            // #3386 review: operator-visible through the tracing channel.
            Ok(outcome) if outcome.output.status.success() => {
                crate::core::tmux::warn_if_options_unverified(&outcome, &name);
            }
            Ok(_) | Err(_) => {
                let e = anyhow::anyhow!(
                    "failed to create tmux session {name} in {workdir} on tmux server {}",
                    server.unwrap_or("default")
                );
                return Err(registered.fail(e).await);
            }
        }
        if already_running {
            return Ok(name);
        }
        if let Err(e) = self.send_client_spec(server, &name, spec) {
            let kill = crate::core::tmux::TmuxCommand::KillSession { name: name.clone() };
            let _ = crate::core::tmux::run_tmux_on(
                &crate::core::tmux::resolve_tmux_binary_or_bare(),
                server,
                &kill,
            );
            return Err(registered.fail(e).await);
        }
        Ok(name)
    }

    /// Write `spec` under this client's home and start `claude` in `session`
    /// on `server` (#8308, #10101).
    ///
    /// What: [`crate::runtime::cli_launch::send_spec_launch_at`] into the spec
    /// directory under the pinned home (#8545) or the process home; the error
    /// names the session and the step that failed. #11270: an Architect it
    /// could not bind is killed and is an error
    /// ([`crate::runtime::architect_bind::require_bound`]). #13351: in a
    /// sandbox the spec and the binding root sit inside the sandbox dir; an
    /// unknown sandbox dir, or a path that leads out, is an error before any
    /// write.
    /// Test: `a_tui_architect_left_unbound_is_killed_and_errors_11270`,
    /// `a_sandboxed_launch_spec_lands_under_the_sandbox_home_13351`.
    pub(crate) fn send_client_spec(
        &self,
        server: Option<&str>,
        session: &str,
        spec: &crate::runtime::launch_spec::LaunchSpec,
    ) -> anyhow::Result<()> {
        // #13351: the sandbox home in a sandbox, as `launch_session` and
        // `connect_session` use; its refusals come before the write.
        let home = self
            .scope()
            .launch_home(self.home.clone())
            .map_err(|why| {
                anyhow::anyhow!(
                    "tmux session {session} created but its launch spec was not written: {why}"
                )
            })?
            .or_else(dirs::home_dir);
        let spec_dir = crate::runtime::cli_launch::spec_dir(home.as_deref()).ok_or_else(|| {
            anyhow::anyhow!("tmux session {session} created but no home holds its launch spec")
        })?;
        // #11270: the grant and the record live under the same home.
        // #13351: so in a sandbox the binding root is the sandbox home's too.
        let root = home
            .filter(|home| home.is_absolute())
            // #11821 P3: under the configured config dir.
            .map(|home| crate::core::config_base::framework_root_under(&home));
        let binding = crate::runtime::cli_launch::send_spec_launch_at(
            root.as_deref(),
            server,
            session,
            spec,
            &spec_dir,
        )
        .map_err(|e| {
            anyhow::anyhow!("tmux session {session} created but failed to start claude: {e}")
        })?;
        let stop = || {
            let kill = crate::core::tmux::TmuxCommand::KillSession {
                name: session.to_owned(),
            };
            crate::core::tmux::run_tmux_on(
                &crate::core::tmux::resolve_tmux_binary_or_bare(),
                server,
                &kill,
            )
            .map_err(|e| e.to_string())
            .and_then(|o| {
                o.status
                    .success()
                    .then_some(())
                    .ok_or_else(|| String::from_utf8_lossy(&o.stderr).trim().to_owned())
            })
        };
        crate::runtime::architect_bind::require_bound(binding, session, stop)
            .map(drop)
            .map_err(anyhow::Error::msg)
    }
}

/// Write the PM prompt for `workdir` under `dir` and build the client launch
/// spec that carries it (#8286, #4467).
///
/// Why: `launch_session` and `connect_session` used to start a bare `claude`
/// when this write failed, so the session ran without its PM instructions. A PM
/// launch has no optional prompt, so both refuse instead. The line is built in
/// `core::model_inject` so it carries the shared inherited-marker scrub the
/// `transcript_saving` doctor check reads (#4467).
/// What: composes the prompt for `workdir`, writes it with
/// [`crate::core::model_inject::write_pm_prompt_file_in`] (production: the
/// process temp dir; `action` is "launch" or "connect" in the refusal text), and returns [`client_claude_spec`] carrying that file;
/// `Err` names the file, the I/O cause and `workdir`. The profile the prompt was
/// composed for also decides the #8992 tool trim and, for an Architect, the
/// #10127 lockdown; a lockdown error refuses the launch.
/// Test: `launch_prompt_spec_refuses_when_the_prompt_file_cannot_be_written`,
/// `connect_prompt_spec_refuses_when_the_prompt_file_cannot_be_written`,
/// `client_prompt_spec_trims_a_pm_launch`,
/// `an_architect_client_prompt_spec_carries_the_lockdown`,
/// `launch_session_writes_the_settings_body_under_the_pinned_home_12077`.
fn client_prompt_spec(
    dir: &std::path::Path,
    workdir: &str,
    config_root: Option<&std::path::Path>,
    home: Option<&std::path::Path>,
    action: &str,
) -> anyhow::Result<crate::runtime::launch_spec::LaunchSpec> {
    let project = std::path::Path::new(workdir);
    // #8992: resolve the profile once, so the prompt and the tool trim agree.
    // This is the resolution `build_system_prompt_for` performs internally.
    let profile = crate::core::session_profile::resolve_ambient(project);
    // #10459: the TUI `/connect` and launch paths run no prep, so the
    // Architect's Claude Code floor is checked here, before the prompt write,
    // the daemon POST and the spawn.
    crate::core::architect_claude_version::require_for_profile(profile)?;
    client_prompt_spec_as(dir, project, config_root, home, action, profile)
}

/// [`client_prompt_spec`] for a resolved `profile` (#10127 test seam).
///
/// #12077: `home` is the launch's pinned home; `None` is the process home.
/// Test: `an_architect_client_prompt_spec_carries_the_lockdown`,
/// `launch_session_writes_the_settings_body_under_the_pinned_home_12077`.
fn client_prompt_spec_as(
    dir: &std::path::Path,
    project: &std::path::Path,
    config_root: Option<&std::path::Path>,
    home: Option<&std::path::Path>,
    action: &str,
    profile: crate::core::session_profile::SessionProfile,
) -> anyhow::Result<crate::runtime::launch_spec::LaunchSpec> {
    // #9012: the PM instructions are runtime content; none refuses the launch.
    let content = crate::core::content_source::framework_content_for(project)
        .map_err(|err| anyhow::anyhow!("cannot compose the PM instructions: {err}"))?;
    let prompt = crate::core::session_launch::build_system_prompt_for_profile(
        &content,
        project,
        None,
        crate::core::output_style::claude_supports_native_output_style(),
        profile,
    );
    let file = crate::core::model_inject::write_pm_prompt_file_in(dir, &prompt, project, action)?;
    let mut spec = client_claude_spec(project, config_root, Some(&file));
    spec.env_set
        .extend(crate::core::pm_tool_trim::trim_env(profile));
    spec.args
        .extend(crate::core::pm_tool_trim::trim_args(profile));
    // #8988: unrelocated, so the policy reads the operator's own `.claude.json`.
    // #8992: the same profile decides whether the skill and tool parts apply.
    // #11821: a broken install.toml refuses the launch (df-D1w).
    // #12077: the body and the project exclude record resolve from the
    // launch's home, as prep's do; unpinned, from the process home as before.
    let settings = match home {
        Some(home) => {
            let root = crate::core::paths::FrameworkPaths::try_under_home(home)
                .map_err(|err| anyhow::anyhow!("refusing to launch: {err}"))?
                .crate_config_root();
            crate::core::launch_policy::provision_settings(&root, project, None, profile)?
        }
        None => crate::core::launch_policy::provision_settings_default(project, None, profile)?,
    };
    // #10127: the owner file and an Architect's deny as ONE `--settings`.
    crate::core::architect_lockdown::Lockdown::PRODUCTION.apply_to_spec(
        profile,
        settings.file.as_deref(),
        &mut spec,
    )?;
    Ok(spec)
}

/// The launch spec the daemon client starts a fresh pane with (#8405, #8308).
///
/// Why: the one seam where `DaemonClient::launch_session` / `connect_session`
/// turn the operator's config into the renderer, split out so a test can drive
/// it from a config root.
/// What: [`crate::runtime::cli_launch::client_spec`] rooted at `cwd`, with the
/// renderer [`crate::core::alt_screen::configured_alternate_screen_in`] reads
/// from `config_root`.
/// Test: `client_claude_spec_follows_the_configured_renderer`.
fn client_claude_spec(
    cwd: &std::path::Path,
    config_root: Option<&std::path::Path>,
    prompt_file: Option<&std::path::Path>,
) -> crate::runtime::launch_spec::LaunchSpec {
    crate::runtime::cli_launch::client_spec(
        cwd,
        prompt_file,
        crate::core::alt_screen::configured_alternate_screen_in(config_root),
    )
}

#[cfg(test)]
mod prompt_refusal_tests {
    /// Drive `client_prompt_spec` with a prompt dir that is a regular file, so
    /// the write fails for real (ENOTDIR), and return the refusal text.
    fn refusal(action: &str) -> (String, String) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let not_a_dir = tmp.path().join("not-a-dir");
        std::fs::write(&not_a_dir, "").expect("plant a file where the prompt dir goes");
        let workdir = tmp.path().to_string_lossy().into_owned();
        let err = super::client_prompt_spec(&not_a_dir, &workdir, None, None, action)
            .expect_err("a PM launch without its prompt must be refused");
        (err.to_string(), not_a_dir.to_string_lossy().into_owned())
    }

    /// #8286: `DaemonClient::launch_session` refuses, naming the file and cause.
    #[test]
    fn launch_prompt_spec_refuses_when_the_prompt_file_cannot_be_written() {
        let (err, file) = refusal("launch");
        assert!(err.contains(&file) && err.contains("os error"), "{err}");
        assert!(err.contains("refusing to launch"), "{err}");
    }

    /// #8286: `DaemonClient::connect_session` refuses, naming the file and cause.
    #[test]
    fn connect_prompt_spec_refuses_when_the_prompt_file_cannot_be_written() {
        let (err, file) = refusal("connect");
        assert!(err.contains(&file) && err.contains("os error"), "{err}");
        assert!(err.contains("refusing to connect"), "{err}");
    }

    /// #8992: a project with no supervisor grant launches a PM, so both
    /// `DaemonClient` paths carry the Artifact switch and the deny flag.
    /// Before the fix the client spec carried neither.
    #[test]
    fn client_prompt_spec_trims_a_pm_launch() {
        let project = tempfile::tempdir().expect("project");
        let dir = tempfile::tempdir().expect("prompt dir");
        let workdir = project.path().to_string_lossy().into_owned();
        for action in ["launch", "connect"] {
            let spec = super::client_prompt_spec(dir.path(), &workdir, None, None, action)
                .expect("a writable prompt dir builds the spec");
            assert!(
                spec.env_set
                    .contains(&("CLAUDE_CODE_DISABLE_ARTIFACT".to_owned(), "1".to_owned())),
                "{spec:?}"
            );
            assert!(
                spec.args
                    .windows(2)
                    .any(|w| w == ["--disallowedTools", "Workflow,DesignSync"]),
                "{spec:?}"
            );
        }
    }

    /// #10127: the daemon client's launch and connect of an Architect carry
    /// the production deny as ONE `--settings` and unset every chat token.
    /// Before the fix the Architect spec carried the bare owner file.
    #[test]
    fn an_architect_client_prompt_spec_carries_the_lockdown() {
        use crate::core::architect_lockdown::{assert_chat_tokens_unset, assert_production_deny};
        let project = tempfile::tempdir().expect("project");
        let dir = tempfile::tempdir().expect("prompt dir");
        for action in ["launch", "connect"] {
            let spec = super::client_prompt_spec_as(
                dir.path(),
                project.path(),
                None,
                None,
                action,
                crate::core::session_profile::SessionProfile::Architect,
            )
            .expect("the Architect spec builds");
            assert_production_deny(&spec.args);
            assert_chat_tokens_unset(&spec.env_unset);
        }
    }
}

#[cfg(test)]
#[path = "session_connect_10459_tests.rs"]
mod architect_version_tests;

#[cfg(test)]
mod renderer_tests {
    /// #8405: both `DaemonClient` launch paths build their line here, so this
    /// pins the seam in both directions. Fails if it ignores the config.
    #[test]
    fn client_claude_spec_follows_the_configured_renderer() {
        let cwd = std::path::Path::new("/w");
        for (alternate_screen, value) in [(true, "0"), (false, "1")] {
            let want = (
                "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN".to_owned(),
                value.to_owned(),
            );
            let root = tempfile::tempdir().expect("tempdir");
            std::fs::write(
                root.path().join("config.yaml"),
                format!("tmux:\n  alternate_screen: {alternate_screen}\n"),
            )
            .expect("write config");
            for prompt in [None, Some(std::path::Path::new("/tmp/p.txt"))] {
                let spec = super::client_claude_spec(cwd, Some(root.path()), prompt);
                assert!(spec.env_set.contains(&want), "want {want:?} in: {spec:?}");
            }
        }
    }

    /// #8453: `launch_session` / `connect_session` type this line into a pane
    /// whose environment comes from the tmux server, so a server started by a
    /// supervisor session carries its `TRUSTY_MPM_SESSION_PROFILE`. The line
    /// must unset it; both launch paths share it.
    #[test]
    fn client_claude_spec_never_passes_on_the_profile_stamp() {
        for prompt in [None, Some(std::path::Path::new("/tmp/p.txt"))] {
            let spec = super::client_claude_spec(std::path::Path::new("/w"), None, prompt);
            assert!(
                spec.env_unset
                    .iter()
                    .any(|n| n == "TRUSTY_MPM_SESSION_PROFILE"),
                "the daemon-client launch must unset the profile stamp: {spec:?}"
            );
        }
    }
}

// #11270: a fresh Architect the TUI step could not bind is killed.
#[cfg(test)]
#[path = "session_connect_11270_tests.rs"]
mod architect_bind_tests;
