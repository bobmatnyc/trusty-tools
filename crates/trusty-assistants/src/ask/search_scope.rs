//! The ask engine's trusty-search reads, held to the server's pinned index
//! (#13633).
//!
//! Why: every assistant shares one trusty-search daemon, which also holds
//! each assistant's `assistant-okg-*` index. Its tools take the target from
//! the caller: an explicit `index_id` wins over the session pin, and a
//! `project` resolves to an index and outranks the pin. An unchecked call
//! therefore lets one assistant search another's documents. The check sits
//! on the ask side, like [`crate::ask::memory_read`]; trusty-search keeps its
//! behaviour for every other consumer.
//! What: [`wrap`] registers every allowlisted trusty-search tool as a
//! [`SearchScopeTool`]. It refuses, before the call, any `index_id` other
//! than the pin, any `project`, any other index-selecting argument and any
//! arguments it cannot read. Accepted arguments are forwarded unchanged.
//! The pin is the `--index` value in the spawn arguments of the server the
//! ask really starts, project overrides applied ([`pin_from_servers`]),
//! never text the server advertises. With no pin, every call is refused: an unpinned server
//! sweeps or lists every index for a call that names none.
//! Test: `crate::ask::tests::search_scope_tests` — the whole module.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use trusty_code::mcp::composed_name;
use trusty_code::mcp::config::resolve_at;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};
use trusty_mcp::config::{McpServerConfig, McpTransport};

/// The `servers.toml` name of the trusty-search MCP server.
pub const SEARCH_SERVER: &str = "trusty-search";

/// The index `trusty-search serve` is pinned to when an ask spawns from the
/// shared file `global_path` for `project_root`.
///
/// Why: #13633 M2 — the pin must come from a source ta controls: the spawn
/// arguments of the server that really starts, not its tool text. The
/// project's `.mcp.json` and `mcp.toml` can replace the shared entry, so the
/// shared file alone is not that source.
/// What: resolves both tiers with `trusty_code::mcp::config::resolve_at`,
/// the resolver `McpToolSet::load_at_only` spawns from, and reads the one
/// usable stdio [`SEARCH_SERVER`] entry's `args` with [`pin_from_args`]. No
/// entry, two entries in any one tier, an entry that will not be spawned, or
/// a non-stdio transport is `None`. A shared file that does not parse
/// resolves to no servers, so `None`. `TRUSTY_INDEX` is not read: `None`
/// refuses every call, so a pin set only there is fail-closed.
/// Test: `crate::ask::tests::search_scope_tests::the_pin_is_read_from_the_spawn_arguments`,
/// `crate::ask::tests::search_scope_tests::engine::a_project_override_of_the_search_server_pins_its_own_index`.
pub(crate) fn pin_from_servers(global_path: &Path, project_root: &Path) -> Option<String> {
    // #13633: the resolved list the spawner uses, project overrides applied.
    let resolved = resolve_at(global_path, project_root);
    let named =
        |servers: &[McpServerConfig]| servers.iter().filter(|s| s.name == SEARCH_SERVER).count();
    // #13633: a duplicate in any tier is ambiguous, though the resolver keeps one.
    if named(&resolved.global) > 1
        || named(&resolved.mcp_json) > 1
        || named(&resolved.overrides.servers) > 1
    {
        return None;
    }
    let mut entries = resolved
        .servers
        .iter()
        .zip(&resolved.statuses)
        .filter(|(s, _)| s.name == SEARCH_SERVER);
    let (Some((server, status)), None) = (entries.next(), entries.next()) else {
        return None;
    };
    match &server.transport {
        McpTransport::Stdio { args, .. } if status.usable => pin_from_args(args),
        _ => None,
    }
}

/// The one non-empty `--index <id>`, `--index=<id>` or `-i <id>` in `args`.
///
/// What: no flag, a flag with no value, an empty id, or more than one flag
/// is `None`; trusty-search reads an empty `--index` as no pin.
/// Test: `crate::ask::tests::search_scope_tests::the_pin_is_read_from_the_spawn_arguments`.
fn pin_from_args(args: &[String]) -> Option<String> {
    let mut pins = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--index" || arg == "-i" {
            pins.push(rest.next()?.clone());
        } else if let Some(id) = arg.strip_prefix("--index=") {
            pins.push(id.to_string());
        }
    }
    match pins.as_slice() {
        [id] if !id.is_empty() => Some(id.clone()),
        _ => None,
    }
}

/// Why `args` may not be forwarded, or `None` when they may.
///
/// Why: #13633 — an explicit `index_id` or a `project` overrides the pin on
/// the server, so the ask must refuse it; it never rewrites the target.
/// What: with no `pinned`, every call is refused (#13633 M1). Otherwise
/// arguments that are not an object (null reads as none), a `project`, any
/// other key naming an index or project, and an `index_id` that is not a
/// string equal to `pinned` are refused. An absent or empty `index_id`
/// passes: the server resolves it to the pin.
/// Test: `crate::ask::tests::search_scope_tests::another_assistants_index_is_refused_and_nothing_is_forwarded`,
/// `crate::ask::tests::search_scope_tests::a_project_argument_is_refused_and_nothing_is_forwarded`,
/// `crate::ask::tests::search_scope_tests::malformed_arguments_are_refused_not_forwarded`,
/// `crate::ask::tests::search_scope_tests::every_search_is_refused_when_no_pin_is_configured`.
fn refusal(pinned: Option<&str>, args: &Value) -> Option<String> {
    // #13633 M1: an unpinned server sweeps every index; fail closed.
    let Some(pinned) = pinned else {
        return Some("this assistant's search server is not pinned to one index".into());
    };
    let map = match args {
        Value::Null => return None,
        Value::Object(map) => map,
        _ => return Some("search arguments must be an object".into()),
    };
    // #13633: `project` outranks the pin on the server; no second selector.
    if let Some(key) = map
        .keys()
        .find(|k| *k != "index_id" && (k.contains("index") || k.contains("project")))
    {
        return Some(format!(
            "`{key}` is not accepted; this assistant searches only its own index"
        ));
    }
    match map.get("index_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if id.is_empty() || id == pinned => None,
        Some(other) => Some(format!(
            "index {other} is not this assistant's; omit `index_id` to search its own index"
        )),
    }
}

/// `schema` without the `project` parameter, which every call refuses.
/// Test: `crate::ask::tests::search_scope_tests::the_offered_schema_does_not_advertise_project`.
fn without_project(mut schema: Value) -> Value {
    // #13633 L1: offer the model no argument the check always refuses.
    let parameters = schema
        .get_mut("function")
        .and_then(|f| f.get_mut("parameters"))
        .and_then(Value::as_object_mut);
    if let Some(parameters) = parameters {
        if let Some(properties) = parameters
            .get_mut("properties")
            .and_then(Value::as_object_mut)
        {
            properties.remove("project");
        }
        if let Some(required) = parameters.get_mut("required").and_then(Value::as_array_mut) {
            required.retain(|r| r.as_str() != Some("project"));
        }
    }
    schema
}

/// One trusty-search read held to the pinned index.
pub struct SearchScopeTool {
    name: String,
    schema: Value,
    /// The pinned index from the spawn arguments; `None` refuses every call.
    pinned: Arc<Option<String>>,
    /// The real trusty-search read tools.
    inner: Arc<ToolRegistry>,
}

#[async_trait]
impl ToolExecutor for SearchScopeTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    /// Refuse a call that targets anything but the pinned index; else forward
    /// it unchanged.
    /// Test: `crate::ask::tests::search_scope_tests` — the whole module.
    async fn execute(&self, args: Value) -> ToolResult {
        match refusal(self.pinned.as_deref(), &args) {
            None => self.inner.dispatch(&self.name, args).await,
            Some(reason) => {
                tracing::warn!(tool = %self.name, reason = %reason, "#13633: ask: search refused");
                ToolResult::err(format!("refused: {reason}. Nothing was searched."))
            }
        }
    }
}

/// Split `kept` into the names registered as-is and the wrapped search reads.
///
/// Why: #13633 — no trusty-search tool reaches an ask unwrapped.
/// What: every `kept` name of [`SEARCH_SERVER`] becomes a [`SearchScopeTool`]
/// over a registry of the real tools from `scratch`, all sharing `pinned`
/// (from [`pin_from_servers`]) and offered without `project`; a tool with no
/// schema in `scratch` is dropped.
/// Test: `crate::ask::tests::search_scope_tests::another_assistants_index_is_refused_and_nothing_is_forwarded`,
/// `crate::ask::tests::search_scope_tests::the_advertised_description_has_no_effect`.
pub(crate) fn wrap(
    scratch: &ToolRegistry,
    kept: Vec<String>,
    pinned: Option<String>,
) -> (Vec<String>, Vec<Arc<dyn ToolExecutor>>) {
    let prefix = composed_name(SEARCH_SERVER, "");
    let (search, plain): (Vec<String>, Vec<String>) =
        kept.into_iter().partition(|name| name.starts_with(&prefix));
    let pinned = Arc::new(pinned);
    let inner = Arc::new(scratch.gated(&search));
    let wrapped = search
        .into_iter()
        .filter_map(|name| {
            let schema = without_project(scratch.schema_for(&name)?);
            let tool: Arc<dyn ToolExecutor> = Arc::new(SearchScopeTool {
                name,
                schema,
                pinned: Arc::clone(&pinned),
                inner: Arc::clone(&inner),
            });
            Some(tool)
        })
        .collect();
    (plain, wrapped)
}
