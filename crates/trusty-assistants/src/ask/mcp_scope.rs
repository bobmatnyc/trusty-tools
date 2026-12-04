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
//! loader; with no table it returns the global file untouched.
//! Test: `super::tests::mcp_scope_tests` — the whole module.

use std::path::{Path, PathBuf};

use trusty_mcp::config::{McpConfigFile, resolve};

use super::slack_read::SLACK_SERVER;
use super::tools::serves_read_only_tools;
use crate::assistants::McpOverrides;

/// Servers an ask spawns only for an instance whose `[mcp].servers` lists them.
pub const INSTANCE_SCOPED_SERVERS: &[&str] = &[SLACK_SERVER];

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
/// servers (none, with a warning, when that file does not parse) resolved
/// with `overrides`, kept to the servers [`ask_wants`], saved owner-only in a
/// fresh temporary directory. Errors name the step that failed; the caller
/// then loads no MCP server.
/// Test: `super::tests::mcp_scope_tests::another_instance_gets_no_slack_tool`,
/// `super::tests::mcp_scope_tests::a_disabled_server_is_not_spawned`.
pub fn scoped_servers(global: &Path, overrides: &McpOverrides) -> Result<ScopedServers, String> {
    if overrides.is_empty() {
        return Ok(ScopedServers {
            path: global.to_path_buf(),
            _dir: None,
        });
    }
    let servers = McpConfigFile::load_or_default(global)
        .map(|file| file.servers)
        .unwrap_or_else(|e| {
            tracing::warn!(
                path = %global.display(),
                error = %e,
                "ask: the global MCP server file could not be read; using the instance's [mcp] servers only",
            );
            Vec::new()
        });
    let mut resolved = resolve(&servers, &overrides.as_overrides());
    resolved.retain(|server| ask_wants(&server.name, overrides));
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
