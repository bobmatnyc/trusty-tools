//! [`SharedMcp`]: the MCP tool set one daemon starts once for all its asks
//! (#12655), and the engine's load of it. Moved out of `ask/mod.rs` to keep
//! that file under the SLOC cap; #13525 moved the load here too.
//! Test: `super::tests::mcp_startup_tests`.

use std::path::Path;
use std::sync::Arc;

use trusty_code::mcp::McpToolSet;

use super::tools::search_scope::pin_from_servers;
use super::{AskEngine, AskError, McpSource, mcp_scope};
use crate::assistants::read_overrides;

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
pub(super) type McpCell = tokio::sync::OnceCell<Arc<LoadedMcp>>;

/// One loaded MCP set and the trusty-search pin it was spawned with.
///
/// Why: #13633 M2 — the ask holds every search to the index the server was
/// spawned pinned to, read from the same resolution (shared file plus project
/// overrides) the set spawned from, never from the server's own tool text.
/// What: derefs to the [`McpToolSet`]; [`LoadedMcp::search_pin`] is
/// [`super::tools::search_scope::pin_from_servers`] of that resolution, or `None`.
/// Test: `super::tests::search_scope_tests::engine::an_ask_spawned_with_an_index_flag_reaches_only_that_index`,
/// `super::tests::search_scope_tests::engine::an_ask_whose_search_server_has_no_index_flag_searches_nothing`,
/// `super::tests::search_scope_tests::engine::a_project_override_of_the_search_server_pins_its_own_index`.
#[derive(Default)]
pub struct LoadedMcp {
    set: McpToolSet,
    search_pin: Option<String>,
}

impl LoadedMcp {
    /// The `--index` trusty-search was spawned with; `None` refuses every search.
    pub fn search_pin(&self) -> Option<&str> {
        self.search_pin.as_deref()
    }
}

impl std::ops::Deref for LoadedMcp {
    type Target = McpToolSet;

    fn deref(&self) -> &McpToolSet {
        &self.set
    }
}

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

    /// A set already loaded with no server: an engine holding it never
    /// loads, spawns or indexes an MCP server (#14169).
    /// Test: `super::tests::replay_tests::a_replay_spawns_no_mcp_server_from_the_home_config`.
    pub(crate) fn loaded_empty() -> Self {
        let cell = McpCell::new_with(Some(Arc::new(LoadedMcp::default())));
        Self(Arc::new(std::sync::Mutex::new(Arc::new(cell))))
    }
}

// #13525: moved from `ask/mod.rs` unchanged, for the SLOC cap.
impl AskEngine {
    /// The shared MCP set, loaded by [`super::AskEngine::load_mcp`] on first use.
    ///
    /// What: #12655 — the first caller loads; a caller arriving meanwhile
    /// waits for that load. The instance's `[mcp]` table and project root are
    /// read at that load, so a change to either reaches the next daemon.
    /// #12453 M39: a failed load leaves the cell empty, so the next ask retries.
    pub(super) async fn mcp_tools(&self, project_root: &Path) -> Result<Arc<LoadedMcp>, AskError> {
        // #12453: the cell is taken once, so a reset cannot swap it mid-load.
        let cell = self.mcp_set.cell();
        let set = cell
            .get_or_try_init(|| async { self.load_mcp(project_root).await.map(Arc::new) })
            .await?;
        Ok(Arc::clone(set))
    }

    /// Load the MCP tool set from this engine's source.
    ///
    /// What: #11650 — spawns only the servers with at least one allowlisted
    /// tool ([`super::serves_read_only_tools`]); the others are never started.
    /// #12453 — honours the instance's `[mcp]` table through
    /// [`super::mcp_scope::scoped_servers`], and spawns an instance-scoped server
    /// (`slack-mcp`) only when that table lists it ([`super::mcp_scope::ask_wants`]).
    /// #12453 M39 (fail closed): with a table, a malformed table, no shared
    /// file path, a global file that does not parse, or a scoped file that
    /// cannot be written is [`AskError::McpScope`]; the ask never falls back
    /// to the global servers and never runs with none. Every server gets the
    /// full handshake bound (#12655); callers go through
    /// [`super::AskEngine::mcp_tools`].
    /// Test: `super::tests::engine_tests::only_servers_with_allowlisted_tools_are_spawned`,
    /// `super::tests::mcp_scope_tests::another_instance_gets_no_slack_tool`,
    /// `super::tests::mcp_startup_tests::a_slow_server_is_in_every_request_and_spawned_once`,
    /// `super::tests::connector_scope_tests::an_unresolvable_scope_refuses_the_ask`,
    /// `super::tests::connector_scope_tests::a_malformed_mcp_table_refuses_the_mcp_load`,
    /// `super::tests::connector_scope_tests::a_refusal_never_echoes_the_servers_file`.
    async fn load_mcp(&self, project_root: &Path) -> Result<LoadedMcp, AskError> {
        let read = read_overrides(&self.home);
        if read.error.is_some() {
            // #12453 M39: was a warning and the global servers. The detail is
            // left out: a schema error's first line can quote a value.
            return Err(AskError::McpScope(format!(
                "the `[mcp]` table in `{}` does not parse or does not match its schema",
                read.path.display()
            )));
        }
        let overrides = read.overrides;
        let wanted = |server: &str| mcp_scope::ask_wants(server, &overrides);
        let global = match &self.mcp {
            McpSource::Live if overrides.is_empty() => {
                // #13633: the pin of the resolution `load_only` spawns from; none under a test.
                let global = crate::mcp::shared::shared_path().ok();
                let pin = || {
                    global
                        .as_deref()
                        .filter(|_| !trusty_common::running_under_test_harness())
                        .and_then(|path| pin_from_servers(path, project_root))
                };
                let before = pin();
                let set = McpToolSet::load_only(project_root, &wanted).await;
                let search_pin = settled(before, pin());
                return Ok(LoadedMcp { set, search_pin });
            }
            // #12453: as `load_only`, never the operator's file under a test.
            McpSource::Live if trusty_common::running_under_test_harness() => {
                return Ok(LoadedMcp::default());
            }
            McpSource::Live => crate::mcp::shared::shared_path().map_err(|e| {
                AskError::McpScope(format!("no shared MCP server file path resolves: {e}"))
            })?,
            McpSource::At(path) => path.clone(),
        };
        let scoped = mcp_scope::scoped_servers(&global, &overrides).map_err(AskError::McpScope)?;
        // #13633: the pin of the very resolution the set spawns from.
        let before = pin_from_servers(scoped.path(), project_root);
        let set = McpToolSet::load_at_only(scoped.path(), project_root, &wanted).await;
        let search_pin = settled(before, pin_from_servers(scoped.path(), project_root));
        Ok(LoadedMcp { set, search_pin })
    }
}

/// The pin read before and after the spawn, or `None` when they differ.
///
/// Why: #13633 — the spawner resolves the config itself; a config edited
/// while it spawns could leave the server on a different index than either
/// read. Two equal reads around the spawn bound that window.
fn settled(before: Option<String>, after: Option<String>) -> Option<String> {
    if before == after { before } else { None }
}
