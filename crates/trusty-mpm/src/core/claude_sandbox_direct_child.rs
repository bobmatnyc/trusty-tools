//! The tmux check for an opted-in launch that runs `claude` as a direct child
//! (#12077 part A).
//!
//! Why: `tm run` and `tm prompt` exec `claude` in the calling terminal and
//! create no tmux session, so `TM_WORKSPACE_TMUX` cannot move them. Started
//! from a pane on another tmux server, an opted-in PM would run on that
//! server, outside the one tmux socket its sandbox allows.
//! What: [`refuse_direct_child_off_workspace_server`] decides from injected
//! values; [`require_direct_child_on_workspace_server`] feeds it this
//! process's `$TMUX`, tmux socket directory and the workspace's profile.
//! Test: `claude_sandbox_direct_child_tests.rs`.

use std::path::{Path, PathBuf};

use crate::core::session_launch::SandboxRole;
use crate::core::session_profile::SessionProfile;

/// The variable tmux sets in every pane: `<socket path>,<pid>,<session>`.
pub const TMUX_ENV: &str = "TMUX";

/// An opted-in direct-child launch started from a pane on another tmux
/// server (#12077 part A).
///
/// Why: the command runs `claude` where it is started, so the only fix is to
/// start it elsewhere; the text never promises to move the session.
/// What: names the socket `$TMUX` points at and the workspace server.
/// Test: `a_direct_child_off_the_workspace_server_is_refused_12077`.
#[derive(Debug, thiserror::Error)]
#[error(
    "TM_CLAUDE_SANDBOX=1 asks for the Claude Code sandbox, but this command runs `claude` in \
     the calling terminal, and $TMUX names the tmux server at `{current}`, not the workspace \
     tmux server `{server}` at `{}`, the only tmux server the sandbox allows; refusing before \
     `claude` starts (#12077). Run it from a pane on the workspace tmux server \
     (`tmux -L {server}`) or from outside tmux, or unset TM_CLAUDE_SANDBOX to start without \
     the sandbox",
    .expected.display()
)]
pub struct DirectChildOffWorkspaceServer {
    /// The socket path `$TMUX` names.
    pub current: String,
    /// The workspace tmux server's name.
    pub server: String,
    /// The workspace tmux server's socket path.
    pub expected: PathBuf,
}

/// The socket path a `$TMUX` value names; `None` outside tmux.
///
/// What: the socket is everything before the last two commas
/// (`<socket>,<pid>,<session>`), so a comma inside the path survives. An
/// unset or empty value is `None`. A value with fewer than two commas is
/// returned whole; it matches no socket, so the check refuses (fail closed).
/// Test: `tmux_env_socket_reads_the_socket_field_12077`.
pub fn tmux_env_socket(tmux_env: Option<&str>) -> Option<&str> {
    let value = tmux_env.filter(|v| !v.is_empty())?;
    let fields: Vec<&str> = value.rsplitn(3, ',').collect();
    Some(match fields.as_slice() {
        [_, _, socket] => *socket,
        _ => value,
    })
}

/// `socket` with its directory's symlinks resolved (`/tmp` is `/private/tmp`
/// on macOS); `socket` as given when the directory does not resolve.
fn resolved_socket(socket: &Path) -> PathBuf {
    match (socket.parent(), socket.file_name()) {
        (Some(dir), Some(name)) => std::fs::canonicalize(dir)
            .map(|dir| dir.join(name))
            .unwrap_or_else(|_| socket.to_path_buf()),
        _ => socket.to_path_buf(),
    }
}

/// Refuse an opted-in, sandboxed direct-child launch whose `$TMUX` names a
/// socket other than `expected_socket` (#12077 part A).
///
/// Why: Architect ruling of 2026-12-04 (option A): a direct child runs on the
/// server of the pane it starts in, so that pane must be on the workspace
/// server; outside tmux there is no server to reach.
/// What: `Ok` when not `opted_in`, for the unsandboxed Architect, or outside
/// tmux (`tmux_env` unset or empty). Else the [`tmux_env_socket`] and
/// `expected_socket` are compared exactly as paths after each one's directory
/// has its symlinks resolved; a mismatch refuses. Reads no environment.
///
/// # Errors
///
/// [`DirectChildOffWorkspaceServer`] naming both sockets.
///
/// Test: `a_direct_child_off_the_workspace_server_is_refused_12077`,
/// `a_direct_child_on_the_workspace_server_or_outside_tmux_is_allowed_12077`.
pub fn refuse_direct_child_off_workspace_server(
    opted_in: bool,
    role: SandboxRole,
    tmux_env: Option<&str>,
    expected_socket: &Path,
) -> Result<(), DirectChildOffWorkspaceServer> {
    if !opted_in || role == SandboxRole::Architect {
        return Ok(());
    }
    let Some(current) = tmux_env_socket(tmux_env) else {
        return Ok(());
    };
    if resolved_socket(Path::new(current)) == resolved_socket(expected_socket) {
        return Ok(());
    }
    Err(DirectChildOffWorkspaceServer {
        current: current.to_owned(),
        server: expected_socket
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        expected: expected_socket.to_path_buf(),
    })
}

/// [`refuse_direct_child_off_workspace_server`] for a launch of `profile` in
/// `workspace`: the expected socket is the workspace server's
/// (`server_name_for`, a worktree mapping to its project root) in
/// `socket_dir`, the name a launch creates its pane on.
///
/// # Errors
///
/// [`DirectChildOffWorkspaceServer`].
///
/// Test: `a_direct_child_off_the_workspace_server_is_refused_12077`.
pub fn direct_child_tmux_check(
    opted_in: bool,
    profile: SessionProfile,
    tmux_env: Option<&str>,
    socket_dir: &Path,
    workspace: &Path,
) -> Result<(), DirectChildOffWorkspaceServer> {
    let server = crate::session_manager::launch_server::server_name_for(workspace);
    let expected = crate::core::tmux_server::server_socket_path(socket_dir, &server);
    let role = crate::core::session_launch::sandbox_role_for(profile);
    refuse_direct_child_off_workspace_server(opted_in, role, tmux_env, &expected)
}

/// [`direct_child_tmux_check`] over this process's `$TMUX` (a non-UTF-8 value
/// read lossily, so it refuses), tmux socket directory and `workspace`'s
/// resolved profile; `Ok` at once when not `opted_in`.
///
/// # Errors
///
/// [`DirectChildOffWorkspaceServer`].
///
/// Test: `an_opted_in_prompt_from_another_tmux_server_is_refused_12077`.
pub fn require_direct_child_on_workspace_server(
    opted_in: bool,
    workspace: &Path,
) -> Result<(), DirectChildOffWorkspaceServer> {
    if !opted_in {
        return Ok(());
    }
    let tmux_env = std::env::var_os(TMUX_ENV).map(|v| v.to_string_lossy().into_owned());
    direct_child_tmux_check(
        opted_in,
        crate::core::session_profile::resolve_ambient(workspace),
        tmux_env.as_deref(),
        &crate::core::tmux_server::ambient_socket_dir(),
        workspace,
    )
}

#[cfg(test)]
#[path = "claude_sandbox_direct_child_tests.rs"]
mod tests;
