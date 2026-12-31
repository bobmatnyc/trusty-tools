//! The tool list a replay shows the model (#14169).
//!
//! Why: the sandbox home names no MCP server, Google account or write class,
//! so an engine there offers fewer tools than the live one, and a model
//! cannot choose a tool it does not see.
//! What: [`Offer::of`] builds the list from the REAL home with the live
//! builders ([`build_registry_with`], [`read_only_view_with_slack`]), keeps
//! the schemas and drops every tool. An MCP tool's schema comes from the
//! server's own definition compiled into this binary ([`definitions`]), so no
//! server starts; the tools of a server without one are named in `missing`.
//! It reads files only: no credential store and no process; its one connection
//! asks trusty-memory which folder it serves, for the palace check (#13892).
//! Test: `super::super::tests::replay_tools_tests` — the whole module.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use trusty_code::mcp::McpToolSet;
use trusty_code::mcp::composed_name;
use trusty_code::mcp::config::{read_project_overrides, resolve_at};
use trusty_code::mcp::mcp_json;
use trusty_code::mcp::tool::build_schema;
use trusty_code::tools::ToolRegistry;
use trusty_common::stdio_mcp_client::McpTool;
use trusty_mcp::config::{McpConfigFile, McpServerConfig, McpTransport};

use super::{ReplayCalls, ReplayError, mocks, name_of};
use crate::ask::about_me::{AboutTurn, is_read_class};
use crate::ask::gw_backend::GWORKSPACE_PROVIDER;
use crate::ask::gw_scope::SharedBinding;
use crate::ask::mcp_scope::{ask_wants, resolved_servers};
use crate::ask::memory_read::{MEMORY_SERVER, checked_palace_of};
use crate::ask::owner_turns::AskOrigin;
use crate::ask::slack_channels::SlackReadScope;
use crate::ask::slack_read::SLACK_SERVER;
use crate::ask::tools::search_scope::{SEARCH_SERVER, pin_from_servers};
use crate::ask::tools::{
    READ_ONLY_MCP_TOOLS, ToolScope, build_registry_with, read_only_view_with_slack, reads_only,
    scope_for_turn,
};
use crate::ask::turn_scope::project_root_of;
use crate::assistants::project::read_home_config;
use crate::assistants::{AssistantHome, read_overrides};
use crate::channels::accounts::{ConfigAccountBinding, SignInCheck, SignInProbe};

/// The tools one replay shows, and those it cannot.
pub(super) struct Offer {
    /// The schemas, by tool name.
    pub(super) schemas: Vec<Value>,
    /// The live tools with no definition in this binary, sorted.
    pub(super) missing: Vec<String>,
}

/// Answers "signed in" and looks nothing up.
// #14169: a replay reads no credential store; the config alone says which
// account, and so which tools, the assistant has.
struct NoLookup;

impl SignInProbe for NoLookup {
    fn signed_in(&self, _: &SignInCheck<'_>) -> Result<bool, &'static str> {
        Ok(true)
    }
}

/// The MCP servers a live ask of one home would start.
#[derive(Default)]
struct Configured {
    servers: Vec<McpServerConfig>,
    /// The index trusty-search is pinned to.
    pin: Option<String>,
}

impl Offer {
    /// The live list of `home` for a plain ask from `origin`, over the shared
    /// server file `shared`; `resolved` is a free path inside the sandbox.
    ///
    /// What: the order and the cuts are the live engine's: MCP reads through
    /// their wrappers, the native tools, then the read-only cut of an origin
    /// that is not the owner's. A server that would not answer live is still
    /// listed; that is not known here.
    /// Test: `super::super::tests::replay_tools_tests::the_model_sees_the_live_tools_of_the_real_home`,
    /// `super::super::tests::replay_tools_tests::a_read_only_origin_sees_no_write_tool`.
    pub(super) fn of(
        home: &AssistantHome,
        origin: Option<AskOrigin>,
        shared: Option<&Path>,
        resolved: &Path,
    ) -> Result<Self, ReplayError> {
        let configured = match shared {
            Some(shared) => configured(home, shared, resolved)?,
            None => Configured::default(),
        };
        let (scratch, loaded, mut missing) = defined(&configured);
        let binding: SharedBinding =
            Arc::new(ConfigAccountBinding::with_probe(home, Arc::new(NoLookup)));
        let (mcp, _) = read_only_view_with_slack(
            &scratch,
            &loaded,
            &binding,
            home.id().as_str(),
            checked_palace_of(home),
            SlackReadScope::for_home(home),
            configured.pin.clone(),
        );
        let turn = AboutTurn {
            origin,
            ..AboutTurn::default()
        };
        // #14169: built for its schemas and dropped below; building runs nothing.
        let native = build_registry_with(
            home,
            &McpToolSet::default(),
            binding,
            turn,
            "replay",
            true,
            configured.pin,
        );
        let mcp = match scope_for_turn(origin, None) {
            ToolScope::Full => mcp,
            ToolScope::ReadOnly => {
                missing.retain(|name| is_read_class(name));
                reads_only(&mcp)
            }
        };
        let mut schemas = BTreeMap::new();
        for schema in mcp.schemas().into_iter().chain(native.registry.schemas()) {
            if let Some(name) = name_of(&schema).map(str::to_string) {
                schemas.insert(name, schema);
            }
        }
        missing.sort();
        Ok(Self {
            schemas: schemas.into_values().collect(),
            missing,
        })
    }
}

/// The servers a live ask of `home` starts, resolved as the live load does.
///
/// What: the shared file, the home's `[mcp]` table, then the project's files.
/// The home's table is applied through a file, because the project tier is
/// read against one; it is `resolved`, written without environment values and
/// headers, and deleted once read. A file of any tier that does not parse is an
/// error. A live ask goes on without its servers and only logs that; here the
/// list would be short with nobody told.
/// Test: `super::super::tests::replay_tools_tests::the_homes_own_mcp_table_shapes_the_list`,
/// `super::super::tests::replay_tools_tests::a_broken_mcp_table_stops_the_replay`,
/// `super::super::tests::replay_tools_tests::a_broken_server_file_stops_the_replay`.
fn configured(
    home: &AssistantHome,
    shared: &Path,
    resolved: &Path,
) -> Result<Configured, ReplayError> {
    let failed = ReplayError::ToolList;
    let read = read_overrides(home);
    if read.error.is_some() {
        return Err(failed("the `[mcp]` table does not parse"));
    }
    let config =
        read_home_config(home).map_err(|_| failed("the home's config.toml does not parse"))?;
    let root = project_root_of(home, config.as_ref());
    // #14169: read here also without an `[mcp]` table; `resolve_at` only logs.
    let wanted = resolved_servers(shared, &read.overrides)
        .map_err(|_| failed("the shared MCP server file cannot be read"))?;
    let broken = [
        read_project_overrides(&root).1,
        mcp_json::read_entries(&mcp_json::path_for(&root)).1,
    ];
    if broken.iter().any(|issues| !issues.is_empty()) {
        return Err(failed("an MCP server file of the project does not parse"));
    }
    let scoped = !read.overrides.is_empty();
    if scoped {
        McpConfigFile::new(wanted.into_iter().map(without_values).collect())
            .save(resolved)
            .map_err(|_| failed("the resolved MCP server list cannot be written"))?;
    }
    let path = if scoped { resolved } else { shared };
    let servers = resolve_at(path, &root)
        .usable()
        .into_iter()
        .filter(|server| ask_wants(&server.name, &read.overrides))
        .cloned()
        .collect();
    let pin = pin_from_servers(path, &root);
    if scoped {
        std::fs::remove_file(resolved)
            .map_err(|_| failed("the resolved MCP server list cannot be deleted"))?;
    }
    Ok(Configured { servers, pin })
}

/// `server` without its environment values, headers and extra keys, which can
/// hold a secret and do not change a tool list.
fn without_values(mut server: McpServerConfig) -> McpServerConfig {
    server.extensions.clear();
    match &mut server.transport {
        McpTransport::Stdio { env, .. } => env.clear(),
        McpTransport::Http { headers, .. } | McpTransport::Sse { headers, .. } => headers.clear(),
        // #14169: the enum is open; a new transport is not stdio, so the live
        // load starts no such server either.
        _ => server.enabled = false,
    }
    server
}

/// The tools of `configured` as mocks, their names, and the allowlisted names
/// that have no definition here.
fn defined(configured: &Configured) -> (ToolRegistry, Vec<String>, Vec<String>) {
    let (mut schemas, mut missing) = (Vec::new(), Vec::new());
    for server in &configured.servers {
        let known: Vec<Value> = definitions(server, configured.pin.as_deref())
            .iter()
            .filter_map(|tool| build_schema(&server.name, tool).ok())
            .collect();
        let allowed = READ_ONLY_MCP_TOOLS
            .iter()
            .filter(|(name, _)| *name == server.name)
            .flat_map(|(name, tools)| tools.iter().map(move |tool| composed_name(name, tool)));
        missing.extend(
            allowed.filter(|name| !known.iter().any(|s| name_of(s) == Some(name.as_str()))),
        );
        schemas.extend(known);
    }
    let loaded = schemas
        .iter()
        .filter_map(|s| name_of(s).map(str::to_string))
        .collect();
    (mocks(&schemas, &ReplayCalls::default()), loaded, missing)
}

/// The tools `server` lists, from its definition in this workspace; empty for
/// a server that has none this crate links.
///
/// Why: these functions are what the servers answer `tools/list` with, so the
/// text is the real one as of this build.
/// Test: `super::super::tests::replay_tools_tests::a_server_without_a_definition_is_named`.
fn definitions(server: &McpServerConfig, pin: Option<&str>) -> Vec<McpTool> {
    let listed = match server.name.as_str() {
        SEARCH_SERVER => trusty_search::mcp::tools::tool_descriptors_pinned(pin),
        MEMORY_SERVER => {
            trusty_memory::tools::definitions::tool_definitions_with(names_a_palace(server))
        }
        GWORKSPACE_PROVIDER => trusty_gworkspace::tools::tool_list_response(),
        SLACK_SERVER => trusty_channels::slack::tools::tool_list_response(),
        _ => return Vec::new(),
    };
    let tools = listed.get("tools").unwrap_or(&listed);
    let text = |tool: &Value, key: &str| tool[key].as_str().map(str::to_string);
    tools
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| {
            Some(McpTool {
                name: text(tool, "name")?,
                description: text(tool, "description"),
                input_schema: tool["inputSchema"].clone(),
            })
        })
        .collect()
}

/// Whether `server` starts with a default palace, which makes `palace`
/// optional in its schemas.
fn names_a_palace(server: &McpServerConfig) -> bool {
    match &server.transport {
        McpTransport::Stdio { args, .. } => args
            .iter()
            .any(|a| a == "--palace" || a.starts_with("--palace=")),
        _ => false,
    }
}
