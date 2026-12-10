//! [`SharedMcp`]: the MCP tool set one daemon starts once for all its asks
//! (#12655). Moved out of `ask/mod.rs` to keep that file under the SLOC cap.
//! Test: `super::tests::mcp_startup_tests`.

use std::sync::Arc;

use trusty_code::mcp::McpToolSet;

/// The MCP tool set one daemon starts once and every ask of it reuses.
///
/// Why: #12655 — each ask spawned every MCP server again, so the first ask
/// waited for the slowest cold handshake (about 10 s for a cold
/// `trusty-search serve`), and a tool list that changed between asks broke
/// the prompt cache.
/// What: a cell filled by the first [`super::AskEngine::start_mcp`] or ask of
/// any engine holding a clone; later callers get the same set, and a caller
/// that arrives while it is starting waits for it. Each server keeps the full
/// handshake bound; none is dropped while it is still starting.
/// #12453: [`SharedMcp::reset`] swaps in an empty cell after a dropped ask,
/// so the next caller loads a fresh set and the old one, with its stdio
/// children, dies with its last holder.
/// Test: `super::tests::mcp_startup_tests::a_slow_server_is_in_every_request_and_spawned_once`,
/// `super::tests::mcp_startup_tests::engines_sharing_the_set_spawn_each_server_once`,
/// `super::daemon::tests::a_hang_up_mid_tool_call_replaces_the_shared_mcp_set`.
#[derive(Clone, Default)]
pub struct SharedMcp(Arc<std::sync::Mutex<Arc<McpCell>>>);

/// One load of the MCP set; [`SharedMcp`] holds the current one.
pub(super) type McpCell = tokio::sync::OnceCell<Arc<McpToolSet>>;

impl std::fmt::Debug for SharedMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedMcp")
    }
}

impl SharedMcp {
    /// The current cell. A caller keeps it for its whole load, so a
    /// [`SharedMcp::reset`] meanwhile never hands it a half-filled cell.
    pub(super) fn cell(&self) -> Arc<McpCell> {
        Arc::clone(&self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Forget the current set; the next caller loads a fresh one.
    ///
    /// Why: #12453 — an ask dropped mid tool call can leave a half-written
    /// frame in a stdio child's pipe, and the next request would follow it.
    /// What: swaps in an empty cell under the lock. The old set is dropped,
    /// killing its children (`kill_on_drop`), once its last holder lets go;
    /// a load already running on the old cell finishes there.
    /// Test: `super::daemon::tests::a_hang_up_mid_tool_call_replaces_the_shared_mcp_set`.
    pub fn reset(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Arc::default();
    }
}
