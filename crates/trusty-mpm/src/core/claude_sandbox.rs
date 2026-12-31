//! The opt-in Claude Code sandbox for tm launches (#12077 slice 2).
//!
//! Why (#12077): the sandbox is off by default and opt-in
//! through one switch, and tm never writes a sandbox key into a generic Claude
//! settings file (`<ws>/.claude/settings.json`, `<ws>/.claude/settings.local.json`,
//! `~/.claude/settings.json`) or into tm's user-tier `claude-config/settings.json`.
//! What: [`SANDBOX_OPT_IN_ENV`] is the switch and [`sandbox_opted_in`] reads it.
//! [`opted_in_launch_sandbox`] renders a role's whole policy (project and user
//! tier in one object) for a launch that opted in; the launch carries it as an
//! inline `--settings '<json>'` through
//! [`crate::core::architect_lockdown::Lockdown::with_sandbox`], so no Claude
//! settings file is written. [`detect_tm_sandbox_keys`] reports, read-only,
//! which sandbox keys tm 1.14.14 and 1.14.15 wrote into those files, and
//! [`clean_tm_sandbox_keys_once`] removes them from the project file, once;
//! [`clean_tm_user_sandbox_keys_once`] from tm's user-tier file, once.
//! Test: `claude_sandbox_tests.rs`.

use std::path::Path;

use serde_json::{Map, Value};

use crate::core::session_launch::{
    SandboxInputs, SandboxRole, launch_sandbox_inputs, project_policy, user_policy,
};

#[path = "claude_sandbox_detect.rs"]
mod detect;
pub use detect::{TmSandboxKey, detect_tm_sandbox_keys};

// #12077 slice 3: the one allowed write to the project's generic settings file.
#[path = "claude_sandbox_cleanup.rs"]
mod cleanup;
pub use cleanup::{
    CLEANUP_MARKER_FILE, CleanupOutcome, SandboxCleanupError, clean_tm_sandbox_keys_on_launch,
    clean_tm_sandbox_keys_on_launch_scoped, clean_tm_sandbox_keys_once,
};

// #12077 slice 3b: the same one-time pass over tm's user-tier settings file.
#[path = "claude_sandbox_cleanup_user.rs"]
mod cleanup_user;
pub use cleanup_user::{
    USER_CLEANUP_MARKER_FILE, UserCleanupOutcome, clean_tm_user_sandbox_keys_once,
};

// #12127: the same one-time pass for the four launch keys tm moved inline.
#[path = "claude_settings_keys_cleanup.rs"]
mod launch_keys_cleanup;
pub use launch_keys_cleanup::{
    LAUNCH_KEYS_CLEANUP_MARKER_FILE, LaunchKeysCleanupOutcome, TmLaunchKeys,
    clean_tm_launch_keys_on_launch, clean_tm_launch_keys_once,
};

// #12077: the same one-time pass for tm's `statusLine`, project and user tier.
#[path = "claude_settings_statusline_cleanup.rs"]
mod statusline_cleanup;
pub use statusline_cleanup::{
    HomeStatuslineOutcome, STATUSLINE_KEY, clean_tm_home_statusline_once, is_tm_statusline_entry,
    user_statusline_files,
};

// #12077 part A: `tm run` and `tm prompt` run `claude` as a direct child.
#[path = "claude_sandbox_direct_child.rs"]
mod direct_child;
pub use direct_child::{
    DirectChildOffWorkspaceServer, TMUX_ENV, direct_child_tmux_check,
    refuse_direct_child_off_workspace_server, require_direct_child_on_workspace_server,
    tmux_env_socket,
};

/// The one opt-in switch: `TM_CLAUDE_SANDBOX=1` turns the sandbox on.
///
/// Why: #12077 — an env var reaches every launch path (`tm launch`, `tm run`,
/// `tm session start`, the divert worker) without a config read, and a
/// daemon-spawned session carries the client's value in its spawn request.
/// What: exactly `1` is on; unset or any other value is off.
/// Test: `only_exactly_one_opts_in`.
pub const SANDBOX_OPT_IN_ENV: &str = "TM_CLAUDE_SANDBOX";

/// The per-workspace role record 1.14.14 wrote under `<ws>/.trusty-mpm/`.
pub const ROLE_RECORD_FILE: &str = "sandbox-roles.json";

/// Whether `value` (the raw [`SANDBOX_OPT_IN_ENV`] value) opts in.
///
/// Test: `only_exactly_one_opts_in`.
pub fn opt_in_from(value: Option<&std::ffi::OsStr>) -> bool {
    value == Some(std::ffi::OsStr::new("1"))
}

/// Whether this process opted in: [`opt_in_from`] over [`SANDBOX_OPT_IN_ENV`].
///
/// Test: `the_process_switch_reads_the_env_var`.
pub fn sandbox_opted_in() -> bool {
    opt_in_from(std::env::var_os(SANDBOX_OPT_IN_ENV).as_deref())
}

/// The inline `--settings` payload for `role`: its [`project_policy`] with
/// its [`user_policy`] merged in.
///
/// Why: #12077 — the two tiers 1.14.14 wrote into two files travel as one
/// argv payload, because Claude Code keeps only the last `--settings`.
/// What: [`merge_settings_payload`] of the user tier into the project tier.
/// Test: `an_opted_in_pm_payload_carries_both_tiers`.
pub fn inline_sandbox_settings(role: SandboxRole, inputs: &SandboxInputs) -> Value {
    let mut payload = project_policy(role, inputs);
    if let Some(user) = user_policy(role) {
        merge_settings_payload(&mut payload, &user);
    }
    payload
}

/// An opt-in that cannot be honoured: the switch is on but no home resolved
/// (#12077 Fail-Open Check).
///
/// Why: the policy names the home's `.ssh`, `.aws` and tool caches; without a
/// home there is no policy, and launching unsandboxed after an explicit
/// opt-in would hide exactly the error the operator asked to watch for.
/// Test: `an_opt_in_with_no_home_refuses_naming_the_switch_12077`.
#[derive(Debug, thiserror::Error)]
#[error(
    "TM_CLAUDE_SANDBOX=1 asks for the Claude Code sandbox in `{}`, but no home directory \
     resolved to build its policy from; refusing the launch rather than starting it \
     unsandboxed (#12077). Set HOME, or unset TM_CLAUDE_SANDBOX to launch without the sandbox",
    .workspace.display()
)]
pub struct NoHomeForSandbox {
    /// The workspace the refused launch was for.
    pub workspace: std::path::PathBuf,
}

/// The sandbox payload a launch of `role` in `workspace` carries, if any.
///
/// Why: #12077 — the default launch carries no sandbox at all, and an
/// explicit opt-in is honoured or refused, never dropped.
/// What: `Ok(None)` unless `opted_in`; opted in, a sandboxed role is first
/// refused off its workspace tmux server
/// ([`refuse_opt_in_without_workspace_tmux`] over `workspace_tmux`, the raw
/// `TM_WORKSPACE_TMUX` value); then [`inline_sandbox_settings`] over
/// [`launch_sandbox_inputs`] once it passes [`verify_unix_sockets`], or
/// [`NoHomeForSandbox`] when `home` is `None`. Reads and writes no file.
///
/// # Errors
///
/// [`OptInSandboxError::NoWorkspaceTmux`] when `opted_in`, `role` is not the
/// Architect and `workspace_tmux` is not `1` (#12077 AC3);
/// [`OptInSandboxError::NoHome`] when `opted_in` and no home resolved;
/// [`OptInSandboxError::Sockets`] when the payload fails
/// [`verify_unix_sockets`] (#12077 AC5).
///
/// Test: `a_default_launch_gets_no_sandbox_payload`,
/// `an_opted_in_pm_payload_carries_both_tiers`,
/// `an_opt_in_with_no_home_refuses_naming_the_switch_12077`,
/// `an_unresolved_daemon_socket_is_left_out_without_refusing_12077`,
/// `an_opted_in_launch_off_the_workspace_server_is_refused_12077`.
pub fn opted_in_launch_sandbox(
    opted_in: bool,
    workspace_tmux: Option<&str>,
    role: SandboxRole,
    workspace: &Path,
    home: Option<&Path>,
) -> Result<Option<Value>, OptInSandboxError> {
    if !opted_in {
        return Ok(None);
    }
    // #12077 AC3: a sandboxed role never runs on the default tmux server. The
    // Architect is unsandboxed and supervises from the default server.
    if role != SandboxRole::Architect {
        refuse_opt_in_without_workspace_tmux(opted_in, workspace_tmux, workspace)?;
    }
    direct_child_sandbox_payload(opted_in, role, workspace, home)
}

/// [`opted_in_launch_sandbox`] without the `TM_WORKSPACE_TMUX` refusal, for
/// a launch that runs `claude` as a direct child and creates no tmux session
/// (`tm run`, `tm prompt`); such a launch first passes
/// [`require_direct_child_on_workspace_server`] (#12077 part A).
///
/// # Errors
///
/// [`OptInSandboxError::NoHome`] or [`OptInSandboxError::Sockets`].
///
/// Test: `run_carries_the_sandbox_inline_only_when_opted_in_12077`,
/// `run_refuses_an_opt_in_with_no_home_12077`.
pub fn direct_child_sandbox_payload(
    opted_in: bool,
    role: SandboxRole,
    workspace: &Path,
    home: Option<&Path>,
) -> Result<Option<Value>, OptInSandboxError> {
    if !opted_in {
        return Ok(None);
    }
    // #12077: Fail-Open Check — an opt-in with no home refuses, never drops.
    let home = home.ok_or_else(|| NoHomeForSandbox {
        workspace: workspace.to_path_buf(),
    })?;
    let inputs = launch_sandbox_inputs(workspace, home);
    let payload = inline_sandbox_settings(role, &inputs);
    // #12077 AC5: the payload reaches exactly the sockets tm adds, or the launch is refused.
    verify_unix_sockets(role, &inputs, &payload)?;
    Ok(Some(payload))
}

/// Why an opted-in launch was refused (#12077).
///
/// Test: `an_opt_in_with_no_home_refuses_naming_the_switch_12077`,
/// `verify_accepts_exactly_the_sockets_tm_writes_12077`,
/// `an_opted_in_launch_off_the_workspace_server_is_refused_12077`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OptInSandboxError {
    /// No home resolved to build the policy from.
    #[error(transparent)]
    NoHome(#[from] NoHomeForSandbox),
    /// The payload's unix-socket reach is not the one tm writes.
    #[error(transparent)]
    Sockets(#[from] SandboxSocketRefusal),
    /// `TM_WORKSPACE_TMUX` is not `1`, so the pane would run on the default
    /// tmux server (#12077 AC3).
    #[error(transparent)]
    NoWorkspaceTmux(#[from] NoWorkspaceTmuxForSandbox),
}

/// An opt-in launch that would run on the default tmux server (#12077 AC3).
///
/// Why: the default server is shared by every session on the host; the
/// sandbox allows only the workspace server's socket, and allowing the
/// default one would give one PM every other session's panes.
/// What: names the workspace server the launch would need
/// ([`crate::session_manager::launch_server::server_name_for`]: a worktree
/// maps to its project root's server).
/// Test: `an_opted_in_launch_off_the_workspace_server_is_refused_12077`.
#[derive(Debug, thiserror::Error)]
#[error(
    "TM_CLAUDE_SANDBOX=1 asks for the Claude Code sandbox in `{}`, but TM_WORKSPACE_TMUX is \
     not `1`, so the session would run on the default tmux server, which every session on \
     the host shares and the sandbox does not allow; refusing the launch (#12077). Set \
     TM_WORKSPACE_TMUX=1 (for a daemon-spawned or resumed session, in the tm daemon's \
     environment) to run it on its workspace tmux server `{server}`, or unset \
     TM_CLAUDE_SANDBOX to start without the sandbox",
    .workspace.display()
)]
pub struct NoWorkspaceTmuxForSandbox {
    /// The workspace the refused launch was for.
    pub workspace: std::path::PathBuf,
    /// The workspace tmux server the launch needs.
    pub server: String,
}

/// Refuse an opt-in launch whose `TM_WORKSPACE_TMUX` is not `1` (#12077 AC3).
///
/// Why: #12077 AC3 — an opted-in launch runs on its workspace tmux server or
/// is refused naming it; there is no new mandatory config.
/// What: `Err` only when `opted_in` and `tmux_env` (the raw
/// `TM_WORKSPACE_TMUX` value) does not opt in to the workspace server; reads
/// nothing but `workspace`'s git registry to name the server.
///
/// # Errors
///
/// [`NoWorkspaceTmuxForSandbox`] naming `workspace`'s server.
///
/// Test: `an_opted_in_launch_off_the_workspace_server_is_refused_12077`,
/// `a_worktree_refusal_names_the_project_root_server_12077`.
pub fn refuse_opt_in_without_workspace_tmux(
    opted_in: bool,
    tmux_env: Option<&str>,
    workspace: &Path,
) -> Result<(), NoWorkspaceTmuxForSandbox> {
    use crate::session_manager::launch_server;
    if !opted_in || launch_server::opted_in(tmux_env) {
        return Ok(());
    }
    Err(NoWorkspaceTmuxForSandbox {
        workspace: workspace.to_path_buf(),
        server: launch_server::server_name_for(workspace),
    })
}

/// [`refuse_opt_in_without_workspace_tmux`] over this process's
/// `TM_WORKSPACE_TMUX`, for a launch of `role` whose opt-in is `opted_in`
/// (#12077 AC3). The Architect is never refused.
///
/// Why: a launch path that creates its tmux session before it builds the
/// payload (`tm connect`, `tm meta run`, the daemon's managed spawn) must
/// refuse before that create (Fail-Open Check).
/// Test: `a_spawn_opted_in_without_workspace_tmux_creates_no_session_12077`.
pub fn require_workspace_tmux(
    opted_in: bool,
    role: SandboxRole,
    workspace: &Path,
) -> Result<(), NoWorkspaceTmuxForSandbox> {
    if role == SandboxRole::Architect {
        return Ok(());
    }
    let tmux_env = crate::session_manager::launch_server::workspace_tmux_env();
    refuse_opt_in_without_workspace_tmux(opted_in, tmux_env.as_deref(), workspace)
}

/// A sandbox payload whose unix-socket reach is not what tm writes (#12077 AC5).
///
/// Test: `verify_accepts_exactly_the_sockets_tm_writes_12077`.
#[derive(Debug, thiserror::Error)]
#[error(
    "TM_CLAUDE_SANDBOX=1: the sandbox settings {0}; refusing the launch rather than starting \
     it with a wider sandbox (#12077)"
)]
pub struct SandboxSocketRefusal(pub String);

/// The `allowUnixSockets` entries tm writes for `role` from `inputs`.
///
/// What: a PM's workspace tmux socket, `trusty-mpm.sock` and
/// [`SandboxInputs::daemon_sockets`] (an unresolved socket is already absent,
/// #12077 AC4); an agent the same without tmux; the unsandboxed Architect
/// none. Never the sccache socket. Derived from the inputs, not from
/// [`project_policy`], so a policy that adds an entry fails the check.
/// Test: `verify_accepts_exactly_the_sockets_tm_writes_12077`.
pub fn expected_unix_sockets(role: SandboxRole, inputs: &SandboxInputs) -> Vec<String> {
    if role == SandboxRole::Architect {
        return Vec::new();
    }
    let tmux = (role == SandboxRole::Pm)
        .then_some(inputs.tmux_socket.as_ref())
        .flatten();
    tmux.into_iter()
        .chain(inputs.mpm_socket.as_ref())
        .chain(&inputs.daemon_sockets)
        .map(|p| p.display().to_string())
        .collect()
}

/// Refuse a `role` payload whose unix-socket reach is not
/// [`expected_unix_sockets`] (#12077 AC5).
///
/// Why: #12077 — nothing read the inline opt-in payload back, so a policy
/// regression could widen the sandbox's socket reach unnoticed.
/// What: for the unsandboxed Architect, nothing; else [`unix_socket_refusal`].
///
/// # Errors
///
/// [`SandboxSocketRefusal`] naming the first wrong entry.
///
/// Test: `verify_accepts_exactly_the_sockets_tm_writes_12077`.
pub fn verify_unix_sockets(
    role: SandboxRole,
    inputs: &SandboxInputs,
    payload: &Value,
) -> Result<(), SandboxSocketRefusal> {
    if role == SandboxRole::Architect {
        return Ok(());
    }
    match unix_socket_refusal(payload, &expected_unix_sockets(role, inputs)) {
        Some(why) => Err(SandboxSocketRefusal(why)),
        None => Ok(()),
    }
}

/// Why `settings` does not reach exactly the `expected` unix sockets, or
/// `None` when it does.
///
/// What: `sandbox.network.allowAllUnixSockets` must be exactly `false`, and
/// `sandbox.network.allowUnixSockets` a list of text holding every `expected`
/// entry and no other. FAIL-CLOSED: absent, `null` or mistyped values refuse.
/// Test: `verify_accepts_exactly_the_sockets_tm_writes_12077`,
/// `a_carrier_socket_tm_did_not_add_refuses_the_opted_in_launch_12077`.
pub fn unix_socket_refusal(settings: &Value, expected: &[String]) -> Option<String> {
    let all = settings.pointer("/sandbox/network/allowAllUnixSockets");
    if all != Some(&Value::Bool(false)) {
        return Some(format!(
            "set `sandbox.network.allowAllUnixSockets` to {}, not `false`",
            all.map_or_else(|| "nothing".to_owned(), Value::to_string)
        ));
    }
    let list = settings.pointer("/sandbox/network/allowUnixSockets");
    let Some(entries) = list.and_then(Value::as_array) else {
        return Some(format!(
            "set `sandbox.network.allowUnixSockets` to {}, not a list",
            list.map_or_else(|| "nothing".to_owned(), Value::to_string)
        ));
    };
    for entry in entries {
        if !entry
            .as_str()
            .is_some_and(|e| expected.iter().any(|x| x == e))
        {
            return Some(format!(
                "allow the unix socket {entry}, which tm did not add"
            ));
        }
    }
    expected
        .iter()
        .find(|want| !entries.iter().any(|e| e.as_str() == Some(want.as_str())))
        .map(|want| format!("lack the unix socket `{want}` tm adds"))
}

/// The `allowUnixSockets` entries of a payload that sandboxes (#12077).
///
/// What: `Ok(None)` for an explicit `sandbox.enabled: false` (the unsandboxed
/// Architect), and for tm's own `allowAllUnixSockets: true` (the narrow
/// worker policy, #14843), which lists no socket to check; else
/// `Ok(Some(entries))` for `true`.
///
/// # Errors
///
/// The refusal reason when `sandbox.enabled` is absent or not a boolean.
///
/// Test: `a_carrier_socket_tm_did_not_add_refuses_the_opted_in_launch_12077`,
/// `a_sandbox_payload_without_enabled_refuses_the_launch_12077`,
/// `a_worker_spec_carries_the_marker_and_the_honest_switch_14843`.
pub fn sandboxed_unix_sockets(payload: &Value) -> Result<Option<Vec<String>>, String> {
    // #12077: only an explicit `false` skips the check; absent or mistyped refuses.
    match payload.pointer("/sandbox/enabled") {
        Some(Value::Bool(false)) => return Ok(None),
        Some(Value::Bool(true)) => {}
        other => {
            return Err(format!(
                "set `sandbox.enabled` to {}, not `true` or `false`",
                other.map_or_else(|| "nothing".to_owned(), Value::to_string)
            ));
        }
    }
    // See #14843: the narrow worker policy allows every socket by design.
    if payload.pointer("/sandbox/network/allowAllUnixSockets") == Some(&Value::Bool(true)) {
        return Ok(None);
    }
    let list = payload.pointer("/sandbox/network/allowUnixSockets");
    Ok(Some(
        list.and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    ))
}

/// An opt-in with `CLAUDE_CONFIG_DIR` unset or not absolute (#10102
/// criterion 1, #12501).
///
/// Why: with no usable `CLAUDE_CONFIG_DIR` the session's user-level settings
/// target falls back to the operator's own `~/.claude`, which every other
/// Claude Code on the host reads; criterion 1 refuses that launch with a remedy.
/// Test: `an_opt_in_without_a_config_dir_refuses_naming_the_variable_12501`.
#[derive(Debug, thiserror::Error)]
#[error(
    "TM_CLAUDE_SANDBOX=1 asks for the Claude Code sandbox, but `CLAUDE_CONFIG_DIR` is unset \
     or not an absolute path, so the session's user-level settings would fall back to your \
     own `~/.claude`; refusing the launch (#10102). Export `CLAUDE_CONFIG_DIR` as an absolute \
     path to a directory you keep for tm sessions, start with `tm launch` or `tm connect` \
     (they use tm's own config dir), or unset TM_CLAUDE_SANDBOX to start without the sandbox"
)]
pub struct NoConfigDirForSandbox;

/// Refuse an opt-in launch whose `CLAUDE_CONFIG_DIR` is unset (#12501).
///
/// Why: #12501 — #12077 dropped the #10102 criterion 1 refusal with the
/// settings-file writer. Only `tm session start` uses the ambient
/// `CLAUDE_CONFIG_DIR` as the session's config dir; `tm launch` and
/// `tm connect` relocate it to the tm-managed dir, so they need no refusal.
/// What: `Err` only when `opted_in` and `config_dir` is `None` or relative (a
/// blank value is relative); reads nothing.
///
/// # Errors
///
/// [`NoConfigDirForSandbox`] when `opted_in` and `config_dir` is not absolute.
///
/// Test: `an_opt_in_without_a_config_dir_refuses_naming_the_variable_12501`.
pub fn refuse_opt_in_without_config_dir(
    opted_in: bool,
    config_dir: Option<&Path>,
) -> Result<(), NoConfigDirForSandbox> {
    // #12501: a blank or relative value is no config dir.
    let usable = config_dir.is_some_and(Path::is_absolute);
    if opted_in && !usable {
        return Err(NoConfigDirForSandbox);
    }
    Ok(())
}

/// [`refuse_opt_in_without_config_dir`] over this process's switch and its
/// non-blank `CLAUDE_CONFIG_DIR` (#12501): the first step of `tm session start`.
///
/// Test: `an_opted_in_session_start_without_claude_config_dir_is_refused_12501`.
pub fn require_config_dir_for_opt_in() -> Result<(), NoConfigDirForSandbox> {
    let config_dir = crate::core::session_record::claude_config_dir_override();
    refuse_opt_in_without_config_dir(sandbox_opted_in(), config_dir.as_deref())
}

/// Merge `payload` into `slot`: objects recurse, lists gain each entry they
/// lack, every other value replaces.
///
/// Why: the sandbox payload joins the owner carrier's `permissions.deny` and
/// the role record unions each role's lists (#10102); one rule serves both.
/// Test: `merging_unions_lists_and_keeps_other_keys`.
pub fn merge_settings_payload(slot: &mut Value, payload: &Value) {
    match payload {
        Value::Object(map) => {
            if !slot.is_object() {
                *slot = Value::Object(Map::new());
            }
            for (key, value) in map {
                merge_settings_payload(&mut slot[key.as_str()], value);
            }
        }
        Value::Array(wanted) => {
            if !slot.is_array() {
                *slot = Value::Array(Vec::new());
            }
            if let Some(list) = slot.as_array_mut() {
                for entry in wanted {
                    if !list.contains(entry) {
                        list.push(entry.clone());
                    }
                }
            }
        }
        other => *slot = other.clone(),
    }
}

#[cfg(test)]
#[path = "claude_sandbox_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "claude_sandbox_cleanup_tests.rs"]
mod cleanup_tests;

#[cfg(test)]
#[path = "claude_sandbox_cleanup_user_tests.rs"]
mod cleanup_user_tests;

#[cfg(test)]
#[path = "claude_settings_keys_cleanup_tests.rs"]
mod launch_keys_cleanup_tests;
