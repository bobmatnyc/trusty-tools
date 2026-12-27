//! The MCP servers one ask may spawn: the global file plus the instance's own
//! `[mcp]` table (#12453).
//!
//! Why: an instance's `[mcp]` table (`servers`, `disabled`;
//! [`McpOverrides`]) already scopes its connectors, but the ask engine loaded
//! the global `servers.toml` alone. A server whose tools reach private data
//! (`slack-mcp`) must reach only the instance that names it.
//! What: [`ask_wants`] is the spawn filter: a server with allowlisted tools,
//! and for an [`INSTANCE_SCOPED_SERVERS`] entry only when the instance's own
//! `[mcp].servers` lists it, even if the global file enables it.
//! [`scoped_servers`] layers the table over the global file with
//! `trusty_mcp::config::resolve` (the one resolver, ADR-0060) and writes the
//! wanted servers to an owner-only temporary `servers.toml` for trusty-code's
//! loader; with no table it returns the global file untouched. #12453 M39:
//! a global file that does not parse is an error, never "no global servers".
//! Test: `super::tests::mcp_scope_tests` — the whole module;
//! `super::tests::metro_north_scope_tests::a_global_only_metro_north_reaches_no_instance`.

use std::path::{Path, PathBuf};

use trusty_mcp::config::{McpConfigFile, McpServerConfig, resolve};

use super::slack_read::SLACK_SERVER;
use super::tools::{METRO_NORTH_SERVER, THINGS_SERVER, serves_read_only_tools};
use crate::assistants::McpOverrides;

/// Servers an ask spawns only for an instance whose `[mcp].servers` lists them.
/// #12453 M39: `trusty-things` too, so a global entry reaches no instance.
pub const INSTANCE_SCOPED_SERVERS: &[&str] = &[
    SLACK_SERVER,
    THINGS_SERVER,
    // #12981: an instance-owned server; a global entry must reach no other instance.
    METRO_NORTH_SERVER,
];

/// Whether an ask for an instance with `overrides` spawns `server`.
/// Test: `super::tests::mcp_scope_tests::slack_is_wanted_only_where_the_instance_lists_it`.
pub fn ask_wants(server: &str, overrides: &McpOverrides) -> bool {
    serves_read_only_tools(server)
        && (!INSTANCE_SCOPED_SERVERS.contains(&server)
            || overrides.servers.iter().any(|s| s.name == server))
}

/// The `servers.toml` one ask loads; a temporary one is deleted on drop.
pub struct ScopedServers {
    path: PathBuf,
    _dir: Option<tempfile::TempDir>,
}

impl ScopedServers {
    /// The file to hand to `McpToolSet::load_at_only`.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The servers file for an instance with `overrides` over `global`.
///
/// What: `global` itself when `overrides` is empty. Otherwise the global
/// servers (an absent file is none) resolved with `overrides`, kept to the
/// servers [`ask_wants`], saved owner-only in a fresh temporary directory.
/// Errors name the step that failed, including a global file that does not
/// parse (#12453 M39); the caller refuses the ask.
/// Test: `super::tests::mcp_scope_tests::another_instance_gets_no_slack_tool`,
/// `super::tests::mcp_scope_tests::a_disabled_server_is_not_spawned`,
/// `super::tests::connector_scope_tests::an_unresolvable_scope_refuses_the_ask`.
pub fn scoped_servers(global: &Path, overrides: &McpOverrides) -> Result<ScopedServers, String> {
    if overrides.is_empty() {
        return Ok(ScopedServers {
            path: global.to_path_buf(),
            _dir: None,
        });
    }
    let resolved = resolved_servers(global, overrides)?;
    let dir = tempfile::tempdir().map_err(|e| format!("temporary directory: {e}"))?;
    let path = dir.path().join("servers.toml");
    McpConfigFile::new(resolved)
        .save(&path)
        .map_err(|e| format!("scoped servers file: {e}"))?;
    Ok(ScopedServers {
        path,
        _dir: Some(dir),
    })
}

/// The servers of `global` resolved with `overrides`, kept to those
/// [`ask_wants`]. Reads `global` only; #14169: a replay lists from it too.
/// Test: `super::tests::mcp_scope_tests::a_disabled_server_is_not_spawned`,
/// `super::tests::replay_tools_tests::the_homes_own_mcp_table_shapes_the_list`.
pub(crate) fn resolved_servers(
    global: &Path,
    overrides: &McpOverrides,
) -> Result<Vec<McpServerConfig>, String> {
    // #12453 M39: fail closed; an unparsed global tier leaves the scope unknown.
    let servers = McpConfigFile::load_or_default(global)
        .map(|file| file.servers)
        .map_err(|e| format!("global server file: {}", first_line(&e.to_string())))?;
    let mut resolved = resolve(&servers, &overrides.as_overrides());
    resolved.retain(|server| ask_wants(&server.name, overrides));
    Ok(resolved)
}

/// The first line of a parse error: the file and position, never the source
/// line the TOML parser quotes below it.
///
/// Why: #12453 M39 — `servers.toml` holds `env` and `headers` values, and a
/// refusal reaches the ask error and the thread's `failed` record. Same rule
/// as `read_home_config`.
/// Test: `super::tests::connector_scope_tests::a_refusal_never_echoes_the_servers_file`.
fn first_line(message: &str) -> &str {
    message.lines().next().unwrap_or("invalid TOML")
}
