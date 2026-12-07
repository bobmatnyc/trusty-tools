//! The user-home writes `tm launch` / `tm connect` perform, under a named home.
//!
//! Why (#8545): both steps resolved the process home themselves, so the
//! `guided_fallback_*` tests that drive the real launch path provisioned the
//! operator's own `~/.trusty-tools/trusty-mpm/claude-config` and swept their
//! `~/.claude` settings. Taking `home` lets a test name a temp dir; production
//! passes `dirs::home_dir()`. Split out of `launch.rs`, which sits at the SLOC cap.
//! Test: `guided_fallback_prepares_the_session_in_the_worktree_not_the_base_clone`.

use std::path::{Path, PathBuf};

/// The home `tm launch` / `tm connect` write their launch files under.
///
/// Why (#11077): a sandboxed client (`TRUSTY_SANDBOX=1`, the env
/// `scripts/sandbox_daemon.sh` sets up) wrote `session-mcp/` and its owner
/// settings under the client's own `$HOME`, outside the sandbox.
/// What: reads the env and the process home, then defers to
/// [`resolve_launch_home`], which lives in the library.
/// Test: `sandboxed_launch_home_is_the_sandbox_home_not_the_process_home`.
pub(crate) fn launch_home() -> anyhow::Result<Option<PathBuf>> {
    resolve_launch_home(
        std::env::var_os("TRUSTY_SANDBOX").as_deref(),
        std::env::var_os(trusty_common::DATA_DIR_OVERRIDE_ENV).as_deref(),
        dirs::home_dir(),
    )
    .map_err(|err| anyhow::anyhow!(err))
}

// #10102: the pure core moved to the library, so the daemon's managed spawn
// names the same sandbox-aware home.
pub(crate) use trusty_mpm::core::launch_home::resolve_launch_home;

/// Relocate `CLAUDE_CONFIG_DIR` for an interactive launch, provisioning and
/// trust-seeding it under `home`.
///
/// Why (issue #4181): one call shared by `tm launch` and `tm connect`. Why
/// relocation preserves #1269 lives on the library function.
/// What: delegates to
/// [`trusty_mpm::core::managed_config::prepare_interactive_config_dir_under`], then
/// warns once when the spawn will relocate with no resolvable
/// `CLAUDE_CODE_OAUTH_TOKEN` — the #2246 shape where a Keychain credential
/// stored under the operator's default config dir is unreadable under the
/// relocated one.
/// Test: `core::managed_config`'s `interactive_config_dir_*` tests.
pub(crate) fn relocate_config_dir(workspace: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let dir =
        trusty_mpm::core::managed_config::prepare_interactive_config_dir_under(workspace, home);
    // #2246: relocating moves which Keychain entry `claude` reads. Say so once
    // rather than let the session present as "logged in, then not logged in".
    if dir.is_some() && trusty_mpm::core::oauth_token::resolve_oauth_token().is_none() {
        eprintln!(
            "warning: no CLAUDE_CODE_OAUTH_TOKEN resolved; this session reads the \
             keychain entry keyed to the tm-managed config dir. If it starts \
             unauthenticated, run `claude setup-token | tm auth set-token` \
             (see issue #2246)."
        );
    }
    dir
}

/// The launch's sandbox step in `workspace` (#10102).
///
/// Why: #8928 step 6 — `tm launch`, `tm connect` and the Architect launch
/// start `claude` only inside the sandbox their role asked for.
/// What: [`trusty_mpm::core::session_launch::apply_launch_sandbox`] for
/// `profile`'s role, with `config_dir` (the relocated `CLAUDE_CONFIG_DIR`) as
/// the user tier. #12077: enforcement is off, so the step writes nothing and
/// refuses nothing; with no home resolved it is skipped.
/// Test: `apply_sandbox_writes_nothing_with_or_without_a_config_dir_12077`,
/// `apply_sandbox_leaves_a_local_override_untouched_12077`,
/// `apply_sandbox_goes_ahead_with_no_home_12077`.
pub(crate) fn apply_sandbox(
    workspace: &Path,
    home: Option<&Path>,
    config_dir: Option<&Path>,
    profile: trusty_mpm::core::session_profile::SessionProfile,
) -> anyhow::Result<()> {
    use trusty_mpm::core::session_launch as sl;
    // #12077: no home is no sandbox refusal; there is nothing to apply.
    let Some(home) = home else { return Ok(()) };
    let inputs = sl::launch_sandbox_inputs(workspace, home);
    // #12077: a CLI launch's opt-in is this process's switch.
    let opted_in = trusty_mpm::core::claude_sandbox::sandbox_opted_in();
    sl::apply_launch_sandbox(sl::sandbox_role_for(profile), &inputs, config_dir, opted_in)
        .map_err(|err| anyhow::anyhow!("{err}"))
}

/// Refuse a launch of `profile` in `workspace` that opted in
/// (`TM_CLAUDE_SANDBOX=1`) without `TM_WORKSPACE_TMUX=1` (#12077 AC3), for a
/// path that creates its tmux session before it builds the payload.
/// Test: `an_opted_in_connect_off_the_workspace_server_is_refused_12077`.
pub(crate) fn require_workspace_tmux(
    workspace: &Path,
    profile: trusty_mpm::core::session_profile::SessionProfile,
) -> anyhow::Result<()> {
    use trusty_mpm::core::{claude_sandbox, session_launch::sandbox_role_for};
    let role = sandbox_role_for(profile);
    Ok(claude_sandbox::require_workspace_tmux(
        claude_sandbox::sandbox_opted_in(),
        role,
        workspace,
    )?)
}

/// The role's inline sandbox payload for a launch of `profile` in `workspace`
/// (#12077), with this process's switch (`TM_CLAUDE_SANDBOX=1`): see
/// [`launch_sandbox_with`].
/// Test: `an_opted_in_session_start_spec_carries_the_sandbox_inline_12077`.
pub(crate) fn launch_sandbox(
    workspace: &Path,
    home: Option<&Path>,
    profile: trusty_mpm::core::session_profile::SessionProfile,
) -> anyhow::Result<Option<serde_json::Value>> {
    let opted_in = trusty_mpm::core::claude_sandbox::sandbox_opted_in();
    // #12077 AC3: and this process's `TM_WORKSPACE_TMUX`.
    let tmux = trusty_mpm::session_manager::launch_server::workspace_tmux_env();
    launch_sandbox_with(workspace, home, profile, opted_in, tmux.as_deref())
}

/// [`launch_sandbox`] with the switch and the raw `TM_WORKSPACE_TMUX` value
/// passed in (#12077).
///
/// What: `None` when not `opted_in`; opted in, the role's payload, or an
/// error naming the switch and the missing home, or the workspace tmux
/// server (#12077 AC3) (Fail-Open Check). Writes no file.
/// Test: `a_cli_launch_refuses_an_opt_in_with_no_home_12077`,
/// `a_cli_launch_refuses_an_opt_in_off_the_workspace_server_12077`.
pub(crate) fn launch_sandbox_with(
    workspace: &Path,
    home: Option<&Path>,
    profile: trusty_mpm::core::session_profile::SessionProfile,
    opted_in: bool,
    workspace_tmux: Option<&str>,
) -> anyhow::Result<Option<serde_json::Value>> {
    let role = trusty_mpm::core::session_launch::sandbox_role_for(profile);
    Ok(trusty_mpm::core::claude_sandbox::opted_in_launch_sandbox(
        opted_in,
        workspace_tmux,
        role,
        workspace,
        home,
    )?)
}

/// Compose the session-scoped MCP config and the owner settings file under
/// `home`'s `~/.trusty-tools/trusty-mpm/` (#7422, #8545, #8988).
///
/// Why: `provision_for_spawn` resolves that root from the process home, so the
/// `guided_fallback_*` tests still wrote the operator's `session-mcp/` after
/// round 2 gave `launch`/`connect` a `home`. #8988: the owner `--settings`
/// file belongs to the same launch, so it is provisioned under the same root.
/// What: `provision_for_spawn_at` under `FrameworkPaths::under(home)`; with no
/// home it keeps `provision_for_spawn`, which reports the unresolvable home.
/// Then [`trusty_mpm::core::launch_policy::provision_settings`] under the same
/// root, which fails the launch only on a broken `install.toml` (#11821
/// df-D1w); `profile` is the launch's resolved
/// profile, which decides whether the #8992 skill and tool parts apply.
/// #12077 part 4c: it also fails when tm's hooks cannot be built or written.
/// #12077: plus, when this process opted in (`TM_CLAUDE_SANDBOX=1`), the
/// role's inline sandbox payload ([`launch_files_with`]); no file is written.
/// Test: `guided_fallback_prepares_the_session_in_the_worktree_not_the_base_clone`,
/// `launch_files_carry_the_hook_body_without_an_owner_12077`; the `--settings` token
/// itself: `isolated_spec_carries_the_owner_settings_after_the_mcp_config`.
pub(crate) fn launch_files(
    workspace: &Path,
    config_dir: Option<&Path>,
    home: Option<&Path>,
    profile: trusty_mpm::core::session_profile::SessionProfile,
) -> anyhow::Result<trusty_mpm::core::launch_policy::LaunchFiles> {
    let opted_in = trusty_mpm::core::claude_sandbox::sandbox_opted_in();
    // #12077 AC3: and this process's `TM_WORKSPACE_TMUX`.
    let tmux = trusty_mpm::session_manager::launch_server::workspace_tmux_env();
    launch_files_with(
        workspace,
        config_dir,
        home,
        profile,
        opted_in,
        tmux.as_deref(),
    )
}

/// [`launch_files`] with the sandbox opt-in and the raw `TM_WORKSPACE_TMUX`
/// value passed in (#12077), so a test never sets process-global env.
/// Test: `launch_files_carry_the_sandbox_only_when_opted_in_12077`.
pub(crate) fn launch_files_with(
    workspace: &Path,
    config_dir: Option<&Path>,
    home: Option<&Path>,
    profile: trusty_mpm::core::session_profile::SessionProfile,
    opted_in: bool,
    workspace_tmux: Option<&str>,
) -> anyhow::Result<trusty_mpm::core::launch_policy::LaunchFiles> {
    // #12077: first, so a refused opt-in writes nothing.
    let sandbox = launch_sandbox_with(workspace, home, profile, opted_in, workspace_tmux)?;
    launch_files_carrying(workspace, config_dir, home, profile, sandbox)
}

/// [`launch_files`] for a launch that runs `claude` as a direct child and
/// creates no tmux session (`tm prompt`): the sandbox payload without the
/// `TM_WORKSPACE_TMUX` refusal, whose text would promise a move this launch
/// cannot make; the caller checked `$TMUX` first (#12077 part A).
/// Test: `an_opted_in_prompt_from_another_tmux_server_is_refused_12077`.
pub(crate) fn direct_child_launch_files(
    workspace: &Path,
    config_dir: Option<&Path>,
    home: Option<&Path>,
    profile: trusty_mpm::core::session_profile::SessionProfile,
) -> anyhow::Result<trusty_mpm::core::launch_policy::LaunchFiles> {
    let role = trusty_mpm::core::session_launch::sandbox_role_for(profile);
    let opted_in = trusty_mpm::core::claude_sandbox::sandbox_opted_in();
    // #12077: first, so a refused opt-in writes nothing.
    let sandbox = trusty_mpm::core::claude_sandbox::direct_child_sandbox_payload(
        opted_in, role, workspace, home,
    )?;
    launch_files_carrying(workspace, config_dir, home, profile, sandbox)
}

/// The MCP config and owner settings of [`launch_files_with`], carrying the
/// already-built `sandbox` payload.
fn launch_files_carrying(
    workspace: &Path,
    config_dir: Option<&Path>,
    home: Option<&Path>,
    profile: trusty_mpm::core::session_profile::SessionProfile,
    sandbox: Option<serde_json::Value>,
) -> anyhow::Result<trusty_mpm::core::launch_policy::LaunchFiles> {
    use trusty_mpm::core::launch_policy::{provision_settings, provision_settings_default};
    use trusty_mpm::core::session_mcp_scope::{provision_for_spawn, provision_for_spawn_at};
    // #11821 P3: the layout of `home`'s install.
    let root =
        home.map(|h| trusty_mpm::core::paths::FrameworkPaths::under_home(h).crate_config_root());
    let provisioned = match &root {
        Some(root) => provision_for_spawn_at(root, workspace, config_dir),
        None => provision_for_spawn(workspace, config_dir),
    };
    let mcp_config = provisioned
        .map_err(|err| anyhow::anyhow!("failed to compose the session-scoped MCP config: {err}"))?;
    // #8988: the owner MCP policy; a failure is a printed notice, never a refusal.
    // #8992: plus the skill and tool parts for a PM `profile`.
    // #11821: except a broken install.toml, which refuses the launch (df-D1w).
    let settings = match &root {
        Some(root) => provision_settings(root, workspace, config_dir, profile),
        None => provision_settings_default(workspace, config_dir, profile),
    }?;
    Ok(trusty_mpm::core::launch_policy::LaunchFiles {
        mcp_config,
        settings: settings.file,
        sandbox,
    })
}

/// Report tm's old hook entries left in `home`'s two `~/.claude/settings*.json`
/// files (#12077 row 12).
///
/// Why: tm does not write the generic Claude settings files, so the launch no
/// longer strips them; the operator is told instead. #5875: those two files
/// only, never a walk of the home tree.
/// What: one stderr warning per file holding tm's exact old entries, or that
/// cannot be read; silent for a clean or absent file, or no home. #12077: the
/// text, which names each entry and the removal, is
/// `LegacyGlobalHooks::warning`.
/// Test: `the_launch_leaves_the_home_settings_file_untouched_12077`,
/// `the_legacy_global_hook_warning_names_each_entry_and_the_removal_12077`.
pub(crate) fn report_global_hooks(home: Option<&Path>) {
    use trusty_mpm::core::standalone::hooks::legacy_global::legacy_global_mpm_hooks_at;
    let Some(home) = home else { return };
    for file in legacy_global_mpm_hooks_at(home) {
        eprintln!("{}", file.warning());
    }
}

#[cfg(test)]
mod tests {
    use super::apply_sandbox;

    /// #8988: a workspace with no owner gets its session-MCP file. #12077 part
    /// 4c: it also gets a settings file now — the body carrying tm's hooks,
    /// egress guard included — so `tm launch`/`tm connect` are never unguarded.
    #[test]
    fn launch_files_carry_the_hook_body_without_an_owner_12077() {
        let home = crate::test_support::hermetic_temp_dir();
        let workspace = crate::test_support::hermetic_temp_dir();
        let config = home.path().join("cfg");
        let pm = trusty_mpm::core::session_profile::SessionProfile::Pm;
        let files = super::launch_files(workspace.path(), Some(&config), Some(home.path()), pm)
            .expect("the session-MCP file is writable under a temp home");
        assert!(files.mcp_config.is_some());
        let body = files.settings.expect("a hook body");
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(body).expect("read body")).expect("JSON");
        use trusty_mpm::core::standalone::hooks::egress::{EgressGuardState, egress_guard_state};
        assert_eq!(egress_guard_state(&value), EgressGuardState::Present);
    }
    /// #11077: a sandboxed client resolves `<sandbox>/home`, never `$HOME`.
    #[test]
    fn sandboxed_launch_home_is_the_sandbox_home_not_the_process_home() {
        use std::ffi::OsStr;
        use std::path::PathBuf;
        let got = super::resolve_launch_home(
            Some(OsStr::new("1")),
            Some(OsStr::new("/tmp/sbx/data")),
            Some(PathBuf::from("/Users/example")),
        )
        .expect("a sandbox with a data override resolves");
        assert_eq!(got, Some(PathBuf::from("/tmp/sbx/home")));
    }

    /// #11077 Fail-Open Check: no usable override under the flag is a refusal.
    #[test]
    fn sandboxed_launch_home_refuses_without_a_data_override() {
        use std::ffi::OsStr;
        use std::path::PathBuf;
        let home = Some(PathBuf::from("/Users/example"));
        for data in [
            None,
            Some(OsStr::new("")),
            Some(OsStr::new("rel/data")),
            Some(OsStr::new("/data")),
        ] {
            let got = super::resolve_launch_home(Some(OsStr::new("1")), data, home.clone());
            assert!(got.is_err(), "{data:?} must refuse, got {got:?}");
        }
    }

    /// #11077: with no sandbox flag the process home is kept unchanged.
    #[test]
    fn unsandboxed_launch_home_is_the_process_home() {
        use std::ffi::OsStr;
        use std::path::PathBuf;
        let home = Some(PathBuf::from("/Users/example"));
        for flag in [None, Some(OsStr::new("0"))] {
            let got =
                super::resolve_launch_home(flag, Some(OsStr::new("/tmp/sbx/data")), home.clone());
            assert_eq!(got.expect("no sandbox never refuses"), home);
        }
    }

    /// #12077: with or without a config dir the launch goes ahead and no
    /// sandbox file is written in the workspace, the config dir or `~/.claude`.
    #[test]
    fn apply_sandbox_writes_nothing_with_or_without_a_config_dir_12077() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).expect("mkdir");
        let home = root.join("home");
        let pm = trusty_mpm::core::session_profile::SessionProfile::Pm;
        let config =
            trusty_mpm::core::paths::FrameworkPaths::under(&home).managed_claude_config_dir();
        for dir in [None, Some(config.as_path())] {
            apply_sandbox(&ws, Some(&home), dir, pm).expect("not refused");
        }
        assert!(!home.join(".claude").exists(), "no `~/.claude` write");
        assert!(!config.join("settings.json").exists(), "no user-tier write");
        assert!(
            !ws.join(".claude/settings.json").exists(),
            "no project write"
        );
        assert!(!ws.join(".trusty-mpm/sandbox-roles.json").exists());
    }

    /// #12077: a local override that turns the sandbox off no longer refuses
    /// the launch, and is left as it was.
    #[test]
    fn apply_sandbox_leaves_a_local_override_untouched_12077() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical");
        let ws = root.join("ws");
        std::fs::create_dir_all(ws.join(".claude")).expect("mkdir");
        let local = ws.join(".claude/settings.local.json");
        let planted = r#"{"sandbox":{"enabled":false}}"#;
        std::fs::write(&local, planted).expect("plant");
        let home = root.join("home");
        let config =
            trusty_mpm::core::paths::FrameworkPaths::under(&home).managed_claude_config_dir();
        let pm = trusty_mpm::core::session_profile::SessionProfile::Pm;
        apply_sandbox(&ws, Some(&home), Some(&config), pm).expect("not refused");
        assert_eq!(std::fs::read_to_string(&local).expect("read"), planted);
    }

    /// #12077: with no home resolved the launch goes ahead and no sandbox
    /// file is written.
    #[test]
    fn apply_sandbox_goes_ahead_with_no_home_12077() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical");
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).expect("mkdir");
        let config = root.join("claude-config");
        let pm = trusty_mpm::core::session_profile::SessionProfile::Pm;
        apply_sandbox(&ws, None, Some(&config), pm).expect("no home is not refused");
        assert!(!config.join("settings.json").exists(), "no user-tier write");
        assert!(
            !ws.join(".claude/settings.json").exists(),
            "no project write"
        );
        assert!(!ws.join(".trusty-mpm/sandbox-roles.json").exists());
    }

    /// #12077 row 12: the launch never writes the generic
    /// `~/.claude/settings.json`, even when it holds tm's exact old hook group.
    #[test]
    fn the_launch_leaves_the_home_settings_file_untouched_12077() {
        let home = crate::test_support::hermetic_temp_dir();
        let settings = home.path().join(".claude").join("settings.json");
        std::fs::create_dir_all(settings.parent().expect("parent")).expect("mkdir");
        let doc = serde_json::json!({"hooks": {"PreToolUse": [{"matcher": "*", "hooks": [
            {"type": "command", "command": "/usr/local/bin/tm hook", "timeout": 5}
        ]}]}});
        std::fs::write(&settings, doc.to_string()).expect("write");
        let before = std::fs::read(&settings).expect("read");

        super::report_global_hooks(Some(home.path()));

        assert_eq!(std::fs::read(&settings).expect("read"), before);
    }
}
