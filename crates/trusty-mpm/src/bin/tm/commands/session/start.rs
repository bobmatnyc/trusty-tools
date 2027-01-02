//! `session start` handler — protected-path routing (#1916).
//!
//! Why: split out of `session.rs` (issue #610 SLOC cap) — the git-repo-detection
//! branch and the preserved in-place fallback are a cohesive, independently
//! testable unit.
//! What: [`start_session`] is the public entry point the `session` dispatcher
//! calls for `SessionAction::Start`; [`start_session_in_place`] is the
//! pre-#1916 in-place deploy-and-start behavior, preserved for directories that
//! are not a recognized git repo.
//! Test: `session_start_dispatches_managed_new_for_github_repo`,
//! `session_start_in_place_refuses_an_unreachable_daemon_before_any_write_10101`
//! in `start_tests.rs`.

use serde::Deserialize;

use crate::cli::SessionAction;
use crate::commands::launch_host::{LaunchHost, settle_claim};
use crate::commands::project::resolve_dir;
use crate::formatters::session::{delegation_roster_line, deploy_summary_line};

/// `session start` — launch a session, routed through protected-path segregation
/// for a recognized GitHub-backed git repo (#1916).
///
/// Why: before this fix, `session start` called `prepare_session` directly on
/// the given/cwd directory and hand-rolled a `POST /sessions` + raw `tmux
/// new-session`/`send-keys`, completely bypassing the protected-path/managed-
/// clone routing `session new` uses (`ManagedNew` → `spawn_managed` →
/// `spawn_managed_inproject`). That meant running `tm session start` inside an
/// ordinary, non-tm-managed git checkout with a remote wrote tm session
/// artifacts (statusline config, deployed agents/skills,
/// `.trusty-mpm/last-instructions.md`) straight into that live checkout — see
/// issue #1916. The confirmed design directive (2026-07-02): "An in-place start
/// should pick up git source info, but it's still running in a protected source
/// tree" — detect project identity from the directory, but launch inside the
/// SAME protected worktree `session new` already provides.
/// What: resolves `dir` (defaulting to cwd) and canonicalizes it. When the
/// resolved directory IS a recognized GitHub-backed git repository — detected
/// via [`crate::commands::guided::derive_project`], the SAME detector the bare
/// `tm` guided default uses (#1916 item 3), so the two surfaces can never
/// diverge on what counts as "protected" — this builds the IDENTICAL
/// [`SessionAction::New`] request `session new`/`ManagedNew` would receive
/// (using the git ROOT as `repo` so a subdirectory invocation still resolves
/// the right project, and an empty `task` for an interactive session, matching
/// the guided default's `launch_new_session_and_attach`) and dispatches it
/// through [`crate::commands::managed_route::run`] — the exact code path
/// `spawn_managed`/`spawn_managed_inproject` serve. When the directory is NOT a
/// recognized git repo (no `.git`, or a git repo with no parseable remote)
/// there is no live source tree to protect: this is the same "just run claude
/// here, no segregation" case `tm connect`'s doc comment documents as
/// supported, so the original in-place `prepare_session` + detached-tmux-start
/// behavior ([`start_session_in_place`]) is preserved unchanged.
/// Test: `session_start_dispatches_managed_new_for_github_repo`,
/// `session_start_in_place_refuses_an_unreachable_daemon_before_any_write_10101`
/// in `start_tests.rs`; `an_opted_in_session_start_without_claude_config_dir_is_refused_12501`
/// for the #12501 refusal.
pub(crate) async fn start_session(
    daemon: &trusty_mpm::client::DaemonClient,
    dir: Option<String>,
) -> anyhow::Result<()> {
    // #12501: the #10102 criterion 1 refusal #12077 dropped; this path uses the ambient dir.
    trusty_mpm::core::claude_sandbox::require_config_dir_for_opt_in()?;
    let path = resolve_dir(dir)?;
    let path = path.canonicalize().unwrap_or(path);
    // Before `derive_project`, which runs git in `path`.
    trusty_mpm::core::harness_root::refuse_bare_shape_in_a_checkout(&path)?;

    if let Some((_source_id, _workspace, git_root)) = crate::commands::guided::derive_project(&path)
    {
        // Protected path: dispatch the IDENTICAL request `session new` builds,
        // through the IDENTICAL chat-core route (`ManagedNew` → `spawn_managed`
        // → `spawn_managed_inproject` for this in-project local-dir case).
        let new_action = SessionAction::New {
            repo: git_root.to_string_lossy().to_string(),
            git_ref: "HEAD".to_string(),
            task: String::new(),
            name_hint: None,
            runtime: trusty_mpm::runtime::RuntimeKind::default(),
            // Empty task → injection is a no-op regardless; keep the turnkey
            // default so `session start` mirrors `session new` semantics (#1903).
            no_inject: false,
            // `session start` has no `--deliverable` surface of its own (#2379).
            deliverable: None,
            // #14699: `session start` spawns a PM, the default kind.
            kind: None,
        };
        crate::commands::managed_route::run(daemon, &new_action).await?;
        return Ok(());
    }

    // #4832: a directory that is not inside ANY git working tree has no project
    // to own its harness state. `prepare_session` would write `.trusty-mpm/`
    // wherever the operator's shell happened to be standing — the observed
    // stray `~/.trusty-mpm/framework/INSTRUCTIONS-COMPILED.md`. Refuse instead.
    // A git repo with no parseable remote still falls through to the in-place
    // path below: `derive_project` returned `None` for the REMOTE, not for the
    // repo, and that project does have a root to write to.
    refuse_outside_a_git_project(&path)?;

    // Not a recognized GitHub-backed remote: no live source tree to protect —
    // preserve the original in-place deploy-and-start behavior.
    // #11077: the sandbox home under `TRUSTY_SANDBOX=1`, as launch/connect use.
    let home = crate::commands::launch_home::launch_home()?;
    // #12048: a malformed `install.toml` refuses the start before any deploy.
    let fw = start_framework_paths(home.as_deref())
        .map_err(|err| anyhow::anyhow!("refusing to deploy the framework: {err}"))?;
    // #9999: the user tier `CLAUDE_CONFIG_DIR` names, as `tm validate --repair` uses.
    let ambient = trusty_mpm::core::session_record::claude_config_dir_override();
    // #13351: the sandbox bounds the config dir; `launch_home` above already
    // refused a sandbox whose dir cannot be determined.
    let scope = trusty_mpm::core::launch_home::sandbox_scope();
    let config_dir = start_config_dir(
        home.as_deref(),
        dirs::home_dir().as_deref(),
        ambient,
        &scope,
    )
    .map_err(|why| anyhow::anyhow!(why))?;
    start_session_in_place(daemon, &path, &fw, home.as_deref(), config_dir.as_deref()).await
}

/// The user-tier config dir `tm session start` prepares under (#10025).
///
/// Why: under `TRUSTY_SANDBOX=1` the home is `<sandbox>/home`, but the client
/// inherits the caller's `CLAUDE_CONFIG_DIR`. Passing that on sent the trust
/// seed, statusLine seed and legacy-hook strip into the real config dir.
/// What: `ambient` only when `home` is `process_home`; a sandbox home keeps
/// the user tier under `<sandbox>/home/.claude`. #13351: in a sandbox, never a
/// dir outside it, even with `HOME=<sandbox>/home`
/// (`config_dir_for_home_in`); `Err` when the sandbox dir is unknown.
/// Test: `a_sandboxed_session_start_writes_nothing_to_the_real_config_dir_10025`,
/// `a_sandboxed_session_start_with_the_sandbox_home_leaves_the_live_config_byte_identical_13351`.
pub(crate) fn start_config_dir(
    home: Option<&std::path::Path>,
    process_home: Option<&std::path::Path>,
    ambient: Option<std::path::PathBuf>,
    scope: &trusty_mpm::core::launch_home::SandboxScope,
) -> Result<Option<std::path::PathBuf>, String> {
    // #10025: a sandbox home never takes the caller's raw `CLAUDE_CONFIG_DIR`.
    trusty_mpm::core::session_launch::config_dir_for_home_in(home, process_home, ambient, scope)
}

/// The framework layout `tm session start` writes under, for a resolved home.
///
/// Why (#11077): `FrameworkPaths::default()` reads the process home, so a
/// sandboxed start wrote `crate_config_root()` outside the sandbox.
/// What: `FrameworkPaths::try_for_home(home)`, the layout `tm launch` reads;
/// a malformed `install.toml` is an error, so the start deploys nothing.
/// Test: `sandboxed_session_start_paths_stay_under_the_sandbox_home`,
/// `session_start_deploys_under_the_config_dir_launch_reads_12048`,
/// `session_start_refuses_a_malformed_install_toml_12048`.
pub(crate) fn start_framework_paths(
    home: Option<&std::path::Path>,
) -> Result<trusty_mpm::core::paths::FrameworkPaths, trusty_common::install_paths::InstallPathsError>
{
    // #12048: `under` ignored `install.toml` `config_dir`, and the lenient
    // readers fell back to `$HOME` on a malformed file; a writer fails closed.
    trusty_mpm::core::paths::FrameworkPaths::try_for_home(home)
}

/// The launch spec `tm session start` starts its in-place pane with (#8405,
/// #8308).
///
/// Why: the one seam where the in-place start turns the config into the
/// renderer, split out so a test can drive it from a config root.
/// What: [`trusty_mpm::runtime::cli_launch::inplace_spec`] rooted at `cwd`,
/// carrying `prompt.file` as `--append-system-prompt-file` (#8286) and
/// `prompt.stamp` as an assigned variable (#8453), with
/// [`trusty_mpm::core::alt_screen::configured_alternate_screen_at`], plus the
/// #8992 tool trim when that stamp names a PM, then the owner `carrier`
/// `--settings` (#8988) — for an Architect merged with the #10127 lockdown
/// deny, its chat tokens unset; a lockdown error refuses the launch. #12077:
/// an opted-in `sandbox` payload joins that one inline `--settings`.
/// Test: `inplace_session_spec_follows_the_configured_renderer`,
/// `inplace_session_spec_carries_the_prompt_file`,
/// `inplace_session_spec_carries_the_profile_stamp`,
/// `inplace_pm_session_spec_trims_the_unused_tools`,
/// `an_architect_inplace_session_spec_carries_the_lockdown`.
pub(crate) fn inplace_session_spec(
    cwd: &std::path::Path,
    config_root: &std::path::Path,
    prompt: &InplacePrompt,
    carrier: Option<&std::path::Path>,
    sandbox: Option<&serde_json::Value>,
) -> anyhow::Result<trusty_mpm::runtime::launch_spec::LaunchSpec> {
    let mut spec = trusty_mpm::runtime::cli_launch::inplace_spec(
        cwd,
        &prompt.file,
        trusty_mpm::core::alt_screen::configured_alternate_screen_at(config_root),
    );
    // #8286: the stamp of the profile the prompt was composed for (#8453).
    spec.env_set.push(prompt.stamp.clone());
    // #8992: that stamp's profile decides the tool trim; a PM drops unused tools.
    let profile =
        trusty_mpm::core::pm_tool_trim::stamped_profile(std::slice::from_ref(&prompt.stamp));
    spec.env_set
        .extend(trusty_mpm::core::pm_tool_trim::trim_env(profile));
    spec.args
        .extend(trusty_mpm::core::pm_tool_trim::trim_args(profile));
    // #10127: the owner file and an Architect's deny as ONE `--settings`.
    trusty_mpm::core::architect_lockdown::Lockdown::PRODUCTION
        .with_sandbox(sandbox)
        .apply_to_spec(profile, carrier, &mut spec)?;
    Ok(spec)
}

/// The in-place start's PM prompt file and the profile stamp it was composed
/// for (#8286, #8453).
#[derive(Debug, Clone)]
pub(crate) struct InplacePrompt {
    /// The written `--append-system-prompt-file` payload.
    pub(crate) file: std::path::PathBuf,
    /// `TRUSTY_MPM_SESSION_PROFILE=<id>` for the same profile resolution.
    pub(crate) stamp: (String, String),
}

/// Refuse a launch from a directory that belongs to no git project (#4832).
///
/// Why: harness state belongs to a project, and outside a repository there is
/// no project to attach it to. The pre-#4832 behavior was to deploy anyway,
/// scattering a `.trusty-mpm/` (plus a `CLAUDE.md` stub and a `.claude/` tier)
/// into whatever directory the operator happened to be in. A clear refusal that
/// names the directory and the remedy is strictly better than a launch that
/// silently litters — and this is the routing point that decides it, so the
/// check cannot be bypassed by a caller that forgets it.
/// What: `Ok(())` when [`trusty_mpm::core::harness_root::harness_root_for`]
/// resolves a checkout for `path`, or `path` is in a bare repository
/// ([`trusty_mpm::core::harness_root::in_bare_repository`]); otherwise an error
/// naming the directory and telling the operator to run `git init` or `cd` into
/// a repository. Split out as a named function so the refusal is unit-testable
/// without a daemon.
/// Test: `session_start_refuses_a_non_git_directory`,
/// `session_start_accepts_a_git_directory`,
/// `session_start_accepts_a_bare_repository`,
/// `session_start_refuses_the_separate_git_directory_of_a_checkout`.
pub(crate) fn refuse_outside_a_git_project(path: &std::path::Path) -> anyhow::Result<()> {
    // git does not answer in a bare repository, so its files are asked too.
    if trusty_mpm::core::harness_root::harness_root_for(path).is_some()
        || trusty_mpm::core::harness_root::in_bare_repository(path)
    {
        return Ok(());
    }
    anyhow::bail!(
        "{} is not inside a git repository, so there is no project to hold this \
         session's state.\n\
         `tm` writes a session's agents, instructions and compiled prompt under the \
         project's `.trusty-mpm/`; starting here would scatter them into this \
         directory instead. Run `git init` here, or `cd` into the repository you \
         meant to work in, and retry.",
        path.display()
    )
}

/// The pre-#1916 `session start` behavior: deploy `prepare_session` directly
/// into `path` and start a detached tmux session there.
///
/// Why: extracted verbatim from the original `SessionAction::Start` arm so the
/// non-git / no-remote "just run claude here" case — [`start_session`]'s doc
/// explains why it remains supported — keeps its exact prior behavior with zero
/// regression risk. `fw` is threaded in (rather than resolved internally via
/// `FrameworkPaths::default()`) so tests can supply a hermetic
/// `FrameworkPaths::under(tempdir)` and exercise this function without writing
/// into the developer's/CI's real `~/.claude`/`~/.trusty-mpm` — the real CLI
/// call site in [`start_session`] still passes `FrameworkPaths::default()`, so
/// production behavior is unchanged.
/// What: runs `prepare_session` (deploys agents AND skills — printing both
/// `deploy_summary_line` counts, #1917 — merges CLAUDE.md, prints the
/// catch-up digest), writes the PM prompt file ([`inplace_prompt_file`],
/// #8286 — a write failure refuses the launch before anything is registered),
/// registers via `POST /sessions`, then creates a detached tmux session rooted
/// at `path` and starts `claude` in it from [`inplace_session_spec`], which
/// carries that file as `--append-system-prompt-file`. #10101: before any of
/// that, a name a managed record holds is refused; the session is created on
/// the workspace server ([`LaunchHost::for_workspace`]) whose socket the
/// registration carries; a create or `claude` start that fails removes the
/// registration and is an `Err`. #10101 D3c: the shared name rule
/// ([`trusty_mpm::client::DaemonClient::claim_launch_name`]) runs first, so
/// an unreachable daemon or a live legacy holder refuses before any write; a
/// `Stopped`/`Errored` managed holder is resumed instead ([`settle_claim`]);
/// a session of the name already on the server is never typed into.
/// Test: `session_start_in_place_refuses_an_unreachable_daemon_before_any_write_10101`,
/// `a_stopped_holder_is_resumed_by_session_start_10101`,
/// `a_failed_resume_reports_and_creates_nothing_10101`,
/// `a_live_legacy_record_refuses_session_start_10101`,
/// `an_in_place_start_never_types_into_a_session_that_already_existed_10101`,
/// `session_start_in_place_writes_the_user_tier_under_the_config_dir_9999`
/// in `start_tests.rs` covers the routing decision hermetically;
/// `session_start_in_place_launches_on_the_workspace_server_10101`,
/// `a_held_name_refuses_the_launch_before_tmux_or_registration` and
/// `a_failed_create_removes_the_registration` the tmux server and failure
/// arms.
async fn start_session_in_place(
    daemon: &trusty_mpm::client::DaemonClient,
    path: &std::path::Path,
    fw: &trusty_mpm::core::paths::FrameworkPaths,
    // #5544: the USER-GLOBAL home `prepare_session` seeds `~/.claude.json` and
    // `~/.claude/settings.json` under. Production passes `dirs::home_dir()`; the
    // test passes a tempdir, which is what lets it stop repointing the process's
    // `$HOME` — a write every sibling test in this binary would observe.
    home: Option<&std::path::Path>,
    // #9999: relocates the user tier off `home`, as `CLAUDE_CONFIG_DIR` does.
    claude_config_dir: Option<&std::path::Path>,
) -> anyhow::Result<()> {
    // #10101: the session's name, and its workspace server; a name a live
    // record holds is refused before anything is written or registered.
    // D3c: an unreachable daemon refuses here too; a Stopped/Errored holder
    // is resumed; this directory's running legacy session is left in place.
    let name = trusty_mpm::core::names::name_from_dir(path);
    let host = LaunchHost::for_workspace(path);
    let claim = daemon.claim_launch_name(&name, path).await?;
    if settle_claim(daemon, claim, &path.to_string_lossy(), None).await? {
        return Ok(());
    }
    // Prepare the custom instructions Claude Code reads at startup:
    // deploy composed agents to `~/.claude/agents/` and merge the
    // project CLAUDE.md. This shared prep is what makes a plain
    // `claude` process behave as a trusty-mpm session.
    // Same real version probe `prepare_session` performs; only the home is
    // supplied explicitly (#5544).
    let native = trusty_mpm::core::output_style::claude_supports_native_output_style();
    match trusty_mpm::core::session_launch::prepare_session_with_home_in(
        fw,
        path,
        None,
        native,
        home,
        claude_config_dir,
    ) {
        Ok(report) => {
            println!(
                "{}",
                deploy_summary_line(
                    "Agents",
                    report.deploy.deployed.len(),
                    report.deploy.skipped.len(),
                    report.deploy.unchanged.len(),
                )
            );
            println!(
                "{}",
                deploy_summary_line(
                    "Skills",
                    report.skill_deploy.deployed.len(),
                    report.skill_deploy.skipped.len(),
                    report.skill_deploy.unchanged.len(),
                )
            );
            if report.instructions.claude_md_created {
                println!("  Created CLAUDE.md stub in {}", path.display());
            }
            // #5544: the count is a floor when a roster read failed; say so.
            println!(
                "{}",
                delegation_roster_line(
                    report.instructions.agent_count,
                    &report.instructions.unreadable_agent_paths,
                )
            );
            for path in &report.instructions.unreadable_agent_paths {
                eprintln!(
                    "error: agent roster incomplete: {} could not be read; \
                     any agent it holds is undelegatable this session",
                    path.display()
                );
            }
            println!(
                "  Merged instructions written to {}",
                report.stash.display()
            );
            // DOC-28 cutover bridge: print catch-up digest as seed context.
            // CUTOVER BRIDGE — remove post-migration (#1762)
            if let Some(ctx) = report.catchup_context {
                println!("\n---\n\n## Recent Activity (catch-up)\n\n{ctx}");
            }
            // Issue #2149: a roster-deploy failure no longer aborts
            // preparation (the trusty-mpm identity/output-style still gets
            // written), but the operator must see it — not just a
            // suspiciously low deploy count above.
            for err in &report.roster_errors {
                eprintln!("error: roster provisioning gap: {err}");
            }
            // #6649: one line per unclean asset kind, and nothing at all when
            // every kind is clean.
            for notice in &report.asset_notices {
                println!("  assets: {notice}");
            }
        }
        // #4752: fatal — refuse to start rather than run a session whose
        // compiled instructions could not be written. Other prep failures stay
        // non-fatal (#2149).
        Err(err) if err.is_fatal() => anyhow::bail!("{err}"),
        Err(err) => eprintln!("warning: session preparation failed: {err}"),
    }

    // #8286: the PM prompt goes to `claude` as `--append-system-prompt-file`,
    // like every other PM launch mode. Built before `POST /sessions`, so a
    // prompt that cannot be written refuses the launch with nothing registered.
    let prompt = inplace_prompt_file(path, &std::env::temp_dir())?;
    // #8308: the launch travels in a spec under this launch's named root.
    // #8405: the config under that root decides the renderer.
    let root = fw.crate_config_root();
    // #8988: unrelocated, so the policy reads the operator's own `.claude.json`.
    // #8992: the stamp's profile decides whether the skill and tool parts apply.
    let profile =
        trusty_mpm::core::pm_tool_trim::stamped_profile(std::slice::from_ref(&prompt.stamp));
    // #11821: a broken install.toml refuses before `POST /sessions` (df-D1w).
    let settings = trusty_mpm::core::launch_policy::provision_settings(&root, path, None, profile)?;
    // #10102: before `POST /sessions`, so a sandbox refusal registers nothing.
    crate::commands::launch_home::apply_sandbox(path, home, claude_config_dir, profile)?;
    // #12077: the role's sandbox rides inline on argv, only when opted in.
    // #12077: an opt-in with no home refuses here, before `POST /sessions`.
    let sandbox = crate::commands::launch_home::launch_sandbox(path, home, profile)?;
    // #10127: built before `POST /sessions`, so a lockdown refusal registers nothing.
    let carrier = settings.file.as_deref();
    let spec = inplace_session_spec(path, &root, &prompt, carrier, sandbox.as_ref())?;
    // #11270: refused before `POST /sessions`, so a refusal adds no record.
    host.refuse_running_architect(&name, &spec)?;

    #[derive(Deserialize)]
    struct Body {
        #[serde(default)]
        name: String,
        id: Option<trusty_mpm::core::session::SessionId>,
    }
    let body: Body = daemon
        .post("/sessions")
        .json(&serde_json::json!({
            "project": path,
            "project_path": path,
            "name": name,
            "tmux_socket": host.socket(),
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    // The daemon only registers session state now — it no longer
    // spawns the tmux host (that caused session proliferation). The
    // CLI owns the actual launch: create a detached tmux session in
    // the project directory and start `claude` in it, on its workspace server
    // (#10101). #2398: the host's create goes through the crate's single
    // session-creation choke point, so the configured scrollback/mouse
    // ergonomics are applied before the pane exists.
    // #10101: every failure from here on removes the registration and
    // reports; nothing is left that names a session which never ran.
    // #10101: `create` attaches (`-A`) to a session of this name already on
    // the server; one this start did not create is never killed or rolled
    // back, as in `tm connect`.
    let already_running = host.has_session(&body.name);
    let registered =
        crate::commands::launch_host::Registered::new(daemon, body.id.filter(|_| !already_running));
    // #11270: an Architect start into a running session is refused before the
    // tmux create, so no supervisor `claude` is left running unbound.
    let reused = already_running
        .then(|| reused_session_notice(&spec, &body.name, &host.describe()))
        .transpose();
    let reused = match reused {
        Ok(notice) => notice,
        Err(e) => return Err(registered.fail(e).await),
    };
    let workdir = path.to_string_lossy().to_string();
    // #11270: an Architect never attaches to a session it did not make.
    let architect = trusty_mpm::runtime::architect_bind::spec_is_architect(&spec);
    if let Err(e) = host.create_for(&body.name, &workdir, architect) {
        // #8286: the manual fallback names the prompt file too.
        let hint = manual_launch_hint(&body.name, &workdir, &prompt.file);
        return Err(registered.fail(e.context(hint)).await);
    }
    // #10101: D3c — a session this start did not create is never typed into,
    // as in `tm connect` (`if !already_running`).
    if let Some(notice) = reused {
        println!("{notice}");
        return Ok(());
    }
    // #2997: disclaim the pane's `claude` off the shared tmux server
    // (same wrapper the daemon + `tm launch`/`connect` paths use).
    // No-op off macOS / under TM_DISABLE_SPAWN_DISCLAIM.
    // #4467: the launch line itself is built in the LIBRARY so it carries the
    // shared inherited-marker scrub and is readable by the
    // `transcript_saving` doctor check.
    // #8286: `spec` carries the prompt `inplace_prompt_file` wrote above.
    let spec_dir = trusty_mpm::runtime::launch_spec::LaunchSpec::root_at(&root);
    // #11270: only a session this start created reaches here (the reused arm
    // returned above); an Architect it could not bind is killed and errors.
    if let Err(e) = host.start_claude(&body.name, &spec, &spec_dir) {
        // Only a session this start created reaches here (D3c guard above).
        host.kill(&body.name);
        let e = anyhow::anyhow!(
            "claude could not be started in tmux session {} on {}: {e:#}; the session was killed",
            body.name,
            host.describe()
        );
        return Err(registered.fail(e).await);
    }
    println!("started session {} (tmux + claude)", body.name);
    Ok(())
}

/// What `tm session start` reports for tmux session `session` on `host` that
/// was already running, given the `spec` it would have launched.
///
/// Why (#11270): the start types nothing into a running session, so an
/// Architect `spec` would end with no bound Architect and exit 0; it is an
/// error naming the remedy instead.
/// What: `Err` with [`trusty_mpm::runtime::architect_bind::refuse_reused`]'s
/// message for an Architect-stamped `spec`; otherwise `Ok` with the
/// left-in-place notice the start prints (unchanged for every other spec).
/// Test: `a_reused_session_refuses_an_architect_spec_11270`,
/// `a_reused_session_keeps_the_notice_for_a_pm_spec_11270`.
pub(crate) fn reused_session_notice(
    spec: &trusty_mpm::runtime::launch_spec::LaunchSpec,
    session: &str,
    host: &str,
) -> anyhow::Result<String> {
    use trusty_mpm::runtime::architect_bind::{refuse_reused, spec_is_architect};
    refuse_reused(spec_is_architect(spec), session).map_err(anyhow::Error::msg)?;
    Ok(format!(
        "tmux session {session} already existed on {host}; left in place, claude was not started in it"
    ))
}

/// The warning printed when the in-place tmux session cannot be created.
///
/// Why (#8286): the operator's manual fallback must start Claude Code with the
/// PM prompt file, like every other PM launch mode.
/// What: names the session, the directory and the
/// `claude --append-system-prompt-file '<file>'` command to run there.
/// Test: `manual_launch_hint_names_the_prompt_file`.
pub(crate) fn manual_launch_hint(
    session: &str,
    workdir: &str,
    prompt_file: &std::path::Path,
) -> String {
    format!(
        "warning: failed to create tmux session {session}; run \
         `claude --append-system-prompt-file '{}'` manually in {workdir}",
        prompt_file.display()
    )
}

/// Write this project's PM prompt to the file the in-place pane hands
/// `claude` as `--append-system-prompt-file` (#8286).
///
/// Why: the in-place start was the one PM launch mode with no prompt carrier —
/// its launch carried no prompt flag, so the session ran on the project
/// `CLAUDE.md` alone. It now composes the prompt through the same seam the
/// guided relaunch uses, so the in-place session receives the same
/// instructions. A prompt that cannot be written refuses the launch, matching
/// #4752's rule that a session never starts without its compiled instructions;
/// launching without the flag would silently repeat the defect.
/// What: resolves the profile once with
/// [`trusty_mpm::core::session_launch::cli_launch`] (no git remote, #8453),
/// writes its prompt under `dir` (production: the process temp dir) through
/// [`trusty_mpm::core::model_inject::write_pm_prompt_file_in`], and returns the
/// written path with that profile's stamp for [`inplace_session_spec`]. `Err`
/// names the file, the I/O cause and the project.
/// Test: `inplace_prompt_file_returns_the_written_prompt_file`,
/// `inplace_prompt_file_refuses_when_the_prompt_file_cannot_be_written`,
/// `inplace_prompt_file_stamps_the_profile_it_composed_for` in
/// `start_tests.rs`; `session_start_refuses_an_unwritable_prompt_before_registering`
/// pins the call-site order.
fn inplace_prompt_file(
    path: &std::path::Path,
    dir: &std::path::Path,
) -> anyhow::Result<InplacePrompt> {
    // #8286: one profile resolution for the prompt and the stamp (#8453).
    // #9012: the PM instructions are runtime content; none refuses here.
    let content = trusty_mpm::core::content_source::framework_content_for(path)
        .map_err(|err| anyhow::anyhow!("cannot compose the PM instructions: {err}"))?;
    let cli = trusty_mpm::core::session_launch::cli_launch(&content, path, None);
    let file =
        trusty_mpm::core::model_inject::write_pm_prompt_file_in(dir, &cli.prompt, path, "launch")?;
    Ok(InplacePrompt {
        file,
        stamp: trusty_mpm::core::session_profile::launch_env(cli.profile),
    })
}

// Unit tests live in session/start_tests.rs (test-file budget: 1500 SLOC).
#[cfg(test)]
#[path = "start_tests.rs"]
mod tests;
