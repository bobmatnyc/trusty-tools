//! [`SharedMcp`]: the MCP tool set one daemon starts once for all its asks
//! (#12655), and the engine's load of it. Moved out of `ask/mod.rs` to keep
//! that file under the SLOC cap; #13525 moved the load here too. #14134:
//! [`retry`] retries, on a later ask, the servers that did not connect.
//! Test: `super::tests::mcp_startup_tests`, `super::tests::mcp_retry_tests`.

mod retry;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use trusty_code::mcp::McpToolSet;

use super::tools::search_scope::{SEARCH_SERVER, pin_from_servers};
use super::{AskEngine, AskError, mcp_scope};
use crate::assistants::read_overrides;
#[cfg(test)]
pub(super) use retry::Backoff;
pub(super) use retry::{McpRetryPolicy, McpSlot};

/// Where the MCP server list comes from.
#[derive(Debug, Clone)]
pub(super) enum McpSource {
    /// The operator's `servers.toml`; loads nothing under a test harness.
    Live,
    /// An explicit `servers.toml`, for tests.
    At(PathBuf),
}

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
/// #14134: the cell holds an [`McpSlot`], whose set a later ask may widen
/// with the servers that did not connect, under `policy`'s backoff.
/// Test: `super::tests::mcp_startup_tests::a_slow_server_is_in_every_request_and_spawned_once`,
/// `super::tests::mcp_startup_tests::engines_sharing_the_set_spawn_each_server_once`,
/// `super::daemon::tests::a_hang_up_mid_tool_call_replaces_the_shared_mcp_set`,
/// `super::tests::mcp_retry_tests::a_server_that_times_out_first_joins_a_later_ask`.
#[derive(Clone, Default)]
pub struct SharedMcp {
    cell: Arc<std::sync::Mutex<Arc<McpCell>>>,
    policy: McpRetryPolicy,
}

/// One load of the MCP set; [`SharedMcp`] holds the current one.
pub(super) type McpCell = tokio::sync::OnceCell<Arc<McpSlot>>;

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

    /// This set widened by `retried`.
    ///
    /// What: the connected servers' clients are shared, never re-spawned.
    /// #14134 / #13633 M2: when the retry spawned trusty-search, its pin is
    /// read from the resolution of that spawn, so the pin is the two reads
    /// [`settled`]: `None` (every search refused) when they differ. Otherwise
    /// the first load's pin stays.
    /// Test: `super::tests::mcp_retry_tests::a_retried_search_server_on_another_index_refuses_every_search`.
    fn merged_with(&self, retried: LoadedMcp) -> LoadedMcp {
        let respawned_search = retried
            .set
            .diagnostics()
            .statuses
            .iter()
            .any(|s| s.name == SEARCH_SERVER);
        let search_pin = if respawned_search {
            settled(self.search_pin.clone(), retried.search_pin)
        } else {
            self.search_pin.clone()
        };
        LoadedMcp {
            set: self.set.merged_with(retried.set),
            search_pin,
        }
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
        Arc::clone(&self.cell.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// A set retried under `policy` rather than the default.
    #[cfg(test)]
    pub(super) fn with_retry_policy(policy: McpRetryPolicy) -> Self {
        Self {
            policy,
            ..Self::default()
        }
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
        *self.cell.lock().unwrap_or_else(|e| e.into_inner()) = Arc::default();
    }

    /// A set already loaded with no server: an engine holding it never
    /// loads, spawns or indexes an MCP server (#14169). It names no
    /// unconnected server, so no later ask retries one (#14134); only
    /// [`SharedMcp::reset`], which no replay calls, would empty it.
    /// Test: `super::tests::replay_tests::a_replay_spawns_no_mcp_server_from_the_home_config`,
    /// `super::tests::replay_tests::a_second_ask_on_the_preloaded_empty_set_starts_no_server`.
    pub(crate) fn loaded_empty() -> Self {
        let policy = McpRetryPolicy::default();
        let slot = McpSlot::new(LoadedMcp::default(), policy);
        let cell = McpCell::new_with(Some(Arc::new(slot)));
        Self {
            cell: Arc::new(std::sync::Mutex::new(Arc::new(cell))),
            policy,
        }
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
    /// #14134: a later caller first retries the servers that did not connect,
    /// when their backoff allows ([`AskEngine::retry_unconnected`]).
    /// #14751: a caller outside an ask (daemon start, `ta approve`) has no
    /// resolved `[ask]` table, so the mode is read from `config.toml` here;
    /// an ask passes its own value to [`Self::mcp_tools_for`] instead.
    /// Test: `super::tests::mcp_retry_tests::a_server_that_times_out_first_joins_a_later_ask`,
    /// `super::tests::local_only_tests::a_local_only_ask_starts_no_mcp_server`.
    pub(super) async fn mcp_tools(&self, project_root: &Path) -> Result<Arc<LoadedMcp>, AskError> {
        let local_only = super::local_only::is_on(&self.home);
        self.mcp_tools_for(project_root, local_only).await
    }

    /// [`Self::mcp_tools`] with the mode given by the caller.
    ///
    /// Why: #14751 — an ask reads `config.toml` once; a second read here could
    /// see the mode flipped and start servers for a local-only ask.
    /// What: with `local_only`, the shared set is reset (stopping any server
    /// loaded before) and an empty set is returned, never cached; without it,
    /// the set loads as usual, so a running daemon follows the mode with no
    /// restart. `config.toml` is not read for the mode.
    /// Test: `super::tests::local_only_tests::mcp_tools_takes_the_mode_from_the_caller`,
    /// `super::tests::local_only_tests::a_running_engine_follows_the_mode_with_no_restart`.
    pub(super) async fn mcp_tools_for(
        &self,
        project_root: &Path,
        local_only: bool,
    ) -> Result<Arc<LoadedMcp>, AskError> {
        // #14751: spawn nothing in local-only mode; each MCP server may reach the network.
        if local_only {
            self.mcp_set.reset();
            return Ok(Arc::new(LoadedMcp::default()));
        }
        // #12453: the cell is taken once, so a reset cannot swap it mid-load.
        let cell = self.mcp_set.cell();
        let policy = self.mcp_set.policy;
        let loaded_here = std::sync::atomic::AtomicBool::new(false);
        let slot = cell
            .get_or_try_init(|| async {
                loaded_here.store(true, std::sync::atomic::Ordering::Relaxed);
                let loaded = self.load_mcp(project_root, None).await?;
                Ok::<_, AskError>(Arc::new(McpSlot::new(loaded, policy)))
            })
            .await?;
        // #14134: the caller that just loaded does not retry what just failed.
        if !loaded_here.load(std::sync::atomic::Ordering::Relaxed) {
            self.retry_unconnected(slot, project_root).await;
        }
        Ok(slot.current())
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
    /// #14134: `only`, when set, narrows the spawn to those servers (a retry).
    async fn load_mcp(
        &self,
        project_root: &Path,
        only: Option<&[String]>,
    ) -> Result<LoadedMcp, AskError> {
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
        let wanted = |server: &str| {
            mcp_scope::ask_wants(server, &overrides)
                && only.is_none_or(|only| only.iter().any(|name| name == server))
        };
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
        let handshake = self.mcp_set.policy.handshake;
        let set =
            McpToolSet::load_at_only_within(scoped.path(), project_root, &wanted, handshake).await;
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
