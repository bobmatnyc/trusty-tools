//! `TRUSTY_INDEX` for the MCP servers tcode spawns for a project (#12813).
//!
//! Why: tm exports `TRUSTY_INDEX` into every MCP server of a session, naming
//! the trusty-search index the daemon confirmed for the project root, and
//! `trusty-search serve` pins to it (#5394). tcode exported nothing, so a
//! trusty-search server under tcode picked its own index for the same root.
//! What: [`confirmed_index_id`] asks the shared registration path
//! (`trusty_common::search_index::ensure_project_indexed`, the call tm's
//! session launch shares) for the id, and returns it only when the daemon
//! confirmed it. [`with_index_env`] adds it to one stdio server's `env`; a
//! value the operator configured for that server wins.
//! Test: `mcp_search_index_env_12813.rs` (integration),
//! `index_env_tests::a_configured_value_wins_and_absence_adds_nothing`.

use std::path::Path;

use trusty_common::search_index::SEARCH_INDEX_ENV;
use trusty_mcp::config::{McpServerConfig, McpTransport};

/// The index id the daemon confirmed for `project_root`, or `None`.
///
/// Why: an id nothing confirmed would point `trusty-search serve` at an index
/// that may not exist (#5091); tm withholds `TRUSTY_INDEX` in the same case.
/// What: runs the blocking find-or-create on a blocking thread, with
/// `allow_sensitive_path: true` as tcode's task-start registration does (a
/// tcode project can be an OS-temp directory, #2747). `None` when the daemon is
/// unreachable, refuses, cannot confirm, this is a test process, or the worker
/// panicked.
/// Test: `a_spawned_mcp_server_receives_the_index_id_tm_exports`,
/// `no_daemon_means_no_index_env_rather_than_a_guess`.
pub(crate) async fn confirmed_index_id(project_root: &Path) -> Option<String> {
    let root = project_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        trusty_common::search_index::ensure_project_indexed(&root, true)
    })
    .await
    .inspect_err(|e| tracing::warn!(error = %e, "mcp: index id lookup did not finish (#12813)"))
    .ok()
    .flatten()
}

/// `server` with `TRUSTY_INDEX = index_id` added to its child environment.
///
/// Why: the id names the project's index for every server of the run, as
/// tm's session-wide export does, but an operator who set the variable for one
/// server meant it.
/// What: a clone of `server`. A stdio server without the variable gains it; a
/// stdio server that sets it, a remote server, and a `None` id are unchanged.
/// Test: `index_env_tests::a_configured_value_wins_and_absence_adds_nothing`.
pub(crate) fn with_index_env(server: &McpServerConfig, index_id: Option<&str>) -> McpServerConfig {
    let mut server = server.clone();
    if let (Some(id), McpTransport::Stdio { env, .. }) = (index_id, &mut server.transport) {
        env.entry(SEARCH_INDEX_ENV.to_string())
            .or_insert_with(|| id.to_string());
    }
    server
}

#[cfg(test)]
#[path = "index_env_tests.rs"]
mod index_env_tests;
