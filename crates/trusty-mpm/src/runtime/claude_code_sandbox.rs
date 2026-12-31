//! The managed launch's sandbox step and the in-place relaunch's `--settings`
//! tail (#10102, #12077), split from `claude_code.rs` for the SLOC cap.
//!
//! Why: every managed spawn, resume and in-place relaunch goes through one
//! sandbox step; #12077 makes the sandbox opt-in and carries it inline.
//! What: [`managed_sandbox`], [`managed_sandbox_at`] and [`inplace_tail_args`];
//! #14843: [`worker_sandbox_at`] and [`mark_worker_spec`].
//! Test: `claude_code_tests.rs`, `worker_sandbox_tests.rs`.

use std::path::Path;

use super::RuntimeError;
use crate::runtime::launch_spec::LaunchSpec;

/// Marks a launch `spec` for the pane's own in-place relaunch (#14843 fix c).
///
/// Why: the relaunch runs in the pane, which cannot ask the daemon whether it
/// is a worker; it reads its env, as it reads the opt-in switch (#12077).
/// What: a `worker` spec sets `TM_WORKER_SANDBOX=1` and, when the operator
/// did not opt in (`opted_in` false), unsets `TM_CLAUDE_SANDBOX`, which the
/// carried payload set; any other spec unsets the marker. The marker is the
/// pane's own env: a command in the worker can drop it for a later relaunch,
/// as it can drop the switch.
/// Test: `a_worker_spec_carries_the_marker_and_the_honest_switch_14843`.
pub(super) fn mark_worker_spec(spec: &mut LaunchSpec, worker: bool, opted_in: bool) {
    use crate::core::claude_sandbox::SANDBOX_OPT_IN_ENV as SWITCH;
    use crate::core::worker_sandbox::WORKER_SANDBOX_ENV as MARKER;
    spec.env_set.retain(|(name, _)| name != MARKER);
    spec.env_unset.retain(|name| name != MARKER);
    if !worker {
        spec.env_unset.push(MARKER.to_owned());
        return;
    }
    spec.env_set.push((MARKER.to_owned(), "1".to_owned()));
    if !opted_in {
        spec.env_set.retain(|(name, _)| name != SWITCH);
        spec.env_unset.retain(|name| name != SWITCH);
        spec.env_unset.push(SWITCH.to_owned());
    }
}

/// The sandbox step of a managed launch in `cwd` (#10102).
///
/// Why: #8928 step 6 — a managed spawn, resume or in-place relaunch goes
/// through the same sandbox step as every other launch path.
/// What: [`crate::core::session_launch::apply_launch_sandbox`] for
/// `profile`'s role, with `config_dir` as the user tier and the home from
/// [`crate::core::launch_home::sandbox_launch_home`]. #12077: enforcement is
/// off, so it writes nothing and refuses nothing; with no home resolved the
/// step is skipped ([`managed_sandbox_at`]). When `opted_in`, it returns the
/// role's inline sandbox payload
/// ([`crate::core::claude_sandbox::opted_in_launch_sandbox`]), still writing
/// no file; otherwise `None`. #14843: a `worker` launch takes
/// [`worker_sandbox_at`] instead, sandboxed whatever `opted_in` says.
/// Test: `spawn_writes_no_sandbox_settings_12077`,
/// `spawn_and_resume_go_ahead_over_a_local_override_12077`,
/// `a_split_config_base_launch_writes_no_sandbox_12077`,
/// `an_opted_in_spawn_and_resume_carry_the_sandbox_inline_12077`.
pub(super) fn managed_sandbox(
    cwd: &Path,
    config_dir: &Path,
    profile: crate::core::session_profile::SessionProfile,
    opted_in: bool,
    worker: bool,
) -> Result<Option<serde_json::Value>, RuntimeError> {
    // #10102: the real (sandbox-aware) home, never `fw.root`'s parent — that is
    // the config base, which can sit off `$HOME`.
    let home = crate::core::launch_home::sandbox_launch_home().map_err(RuntimeError::Spawn)?;
    // #12077 AC3: the env of the process that creates the pane (the daemon, or
    // the pane itself on an in-place relaunch) decides the tmux server.
    let tmux = crate::session_manager::launch_server::workspace_tmux_env();
    let (home, tmux) = (home.as_deref(), tmux.as_deref()); // #12077 AC3
    if worker {
        return worker_sandbox_at(cwd, home, tmux, config_dir, profile, opted_in);
    }
    managed_sandbox_at(cwd, home, tmux, config_dir, profile, opted_in)
}

/// The sandbox step of a worker session's managed launch (#14843).
///
/// Why: a worker reaches memory only through the daemon, so its launch
/// always carries a policy that denies the trusty-memory store: the narrow
/// worker policy, or the agent role plus the store deny when opted in.
/// What: [`crate::core::worker_sandbox::worker_launch_sandbox_in`] for the
/// payload, with `config_dir` as the user tier (refused with no home or a
/// tier that loosens the deny, never dropped), then the same no-write
/// cleanup step as [`managed_sandbox_at`] for `profile`'s role and the
/// operator's own `opted_in`.
/// Test: `a_worker_launch_gets_the_narrow_policy_14843`,
/// `a_worker_launch_with_no_home_is_refused_14843`.
pub(super) fn worker_sandbox_at(
    cwd: &Path,
    home: Option<&Path>,
    workspace_tmux: Option<&str>,
    config_dir: &Path,
    profile: crate::core::session_profile::SessionProfile,
    opted_in: bool,
) -> Result<Option<serde_json::Value>, RuntimeError> {
    use crate::core::session_launch as sl;
    // See #14843: log what tm can see of the fail-permissive sandbox.
    if let Some(why) = crate::core::worker_sandbox::sandbox_backend_gap() {
        tracing::warn!(cwd = %cwd.display(), "#14843: worker sandbox not enforcing: {why}");
    }
    // See #14843: the user tier this launch reads is `config_dir`'s.
    let payload = crate::core::worker_sandbox::worker_launch_sandbox_in(
        opted_in,
        workspace_tmux,
        cwd,
        home,
        Some(config_dir),
    )
    .map_err(RuntimeError::Spawn)?;
    if let Some(home) = home {
        let inputs = sl::launch_sandbox_inputs(cwd, home);
        sl::apply_launch_sandbox(
            sl::sandbox_role_for(profile),
            &inputs,
            Some(config_dir),
            opted_in,
        )
        .map_err(|err| RuntimeError::Spawn(err.to_string()))?;
    }
    Ok(Some(payload))
}

/// [`managed_sandbox`] with the home and the raw `TM_WORKSPACE_TMUX` value
/// passed in (#12077).
///
/// What: with no home, a default launch skips the step and an opted-in one
/// is refused ([`crate::core::claude_sandbox::NoHomeForSandbox`]); an
/// opted-in PM off its workspace tmux server is refused (#12077 AC3);
/// otherwise the no-write sandbox step, then the inline payload when `opted_in`.
/// Test: `managed_sandbox_goes_ahead_with_no_home_12077`,
/// `a_managed_launch_refuses_an_opt_in_off_the_workspace_server_12077`,
/// `a_managed_launch_refuses_an_opt_in_with_no_home_12077`,
/// `an_opted_in_managed_launch_keeps_the_role_record_without_the_env_12077`,
/// `a_default_managed_launch_deletes_the_role_record_despite_the_env_12077`.
pub(super) fn managed_sandbox_at(
    cwd: &Path,
    home: Option<&Path>,
    workspace_tmux: Option<&str>,
    config_dir: &Path,
    profile: crate::core::session_profile::SessionProfile,
    opted_in: bool,
) -> Result<Option<serde_json::Value>, RuntimeError> {
    use crate::core::session_launch as sl;
    let role = sl::sandbox_role_for(profile);
    // #12077: Fail-Open Check — an opt-in with no home refuses the launch.
    let payload = crate::core::claude_sandbox::opted_in_launch_sandbox(
        opted_in,
        workspace_tmux,
        role,
        cwd,
        home,
    )
    .map_err(|err| RuntimeError::Spawn(err.to_string()))?;
    if let Some(home) = home {
        let inputs = sl::launch_sandbox_inputs(cwd, home);
        // #12077: the launch's own opt-in (request or record), not the daemon's env.
        sl::apply_launch_sandbox(role, &inputs, Some(config_dir), opted_in)
            .map_err(|err| RuntimeError::Spawn(err.to_string()))?;
    }
    Ok(payload)
}

/// The in-place relaunch argv after `compose_inplace_args`: the owner
/// `--settings` (with the #12077 opted-in `sandbox` merged in) and the #8992
/// tool trim for `profile`.
///
/// What: #10127 — an Architect's deny joins the owner file as ONE
/// `--settings` ([`crate::core::architect_lockdown::Lockdown::settings_argv`]);
/// its error refuses the relaunch. The exec seam
/// (`build_inplace_exec_command`) drops the chat tokens and sets the trim env.
/// Test: `an_architect_inplace_relaunch_carries_the_lockdown`.
pub(super) fn inplace_tail_args(
    profile: crate::core::session_profile::SessionProfile,
    carrier: Option<&Path>,
    sandbox: Option<&serde_json::Value>,
) -> Result<Vec<String>, RuntimeError> {
    let mut args = crate::core::architect_lockdown::Lockdown::PRODUCTION
        .with_sandbox(sandbox)
        .settings_argv(profile, carrier)
        .map_err(super::lockdown_refusal)?;
    args.extend(crate::core::pm_tool_trim::trim_args(profile));
    Ok(args)
}

#[cfg(test)]
#[path = "claude_code_sandbox_tests.rs"]
mod tests;
