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
//! The pin is read from the `index_id` note `trusty-search serve --index`
//! writes into each schema; with no note, every explicit `index_id` is
//! refused.
//! Test: `crate::ask::tests::search_scope_tests` — the whole module.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

/// The `servers.toml` name of the trusty-search MCP server.
pub const SEARCH_SERVER: &str = "trusty-search";

/// The text before the pinned id in a pinned server's `index_id` note.
const PIN_MARKER: &str = "pinned project index ('";

/// The pinned index a `trusty-search serve` schema advertises, if any.
///
/// What: the id quoted after [`PIN_MARKER`] in the `index_id` property
/// description; `None` when the note is absent or the id is empty.
/// Test: `crate::ask::tests::search_scope_tests::the_pinned_index_or_no_index_passes_unchanged`,
/// `crate::ask::tests::search_scope_tests::an_explicit_index_is_refused_when_the_server_advertises_no_pin`.
fn pinned_in(schema: &Value) -> Option<String> {
    let note =
        schema["function"]["parameters"]["properties"]["index_id"]["description"].as_str()?;
    let (_, tail) = note.split_once(PIN_MARKER)?;
    let (id, _) = tail.split_once("')")?;
    (!id.is_empty()).then(|| id.to_string())
}

/// Why `args` may not be forwarded, or `None` when they may.
///
/// Why: #13633 — an explicit `index_id` or a `project` overrides the pin on
/// the server, so the ask must refuse it; it never rewrites the target.
/// What: arguments that are not an object (null reads as none), a `project`,
/// any other key naming an index or project, and an `index_id` that is not
/// a string equal to `pinned` are refused. An absent or empty `index_id`
/// passes: the server resolves it to the pin.
/// Test: `crate::ask::tests::search_scope_tests::another_assistants_index_is_refused_and_nothing_is_forwarded`,
/// `crate::ask::tests::search_scope_tests::a_project_argument_is_refused_and_nothing_is_forwarded`,
/// `crate::ask::tests::search_scope_tests::malformed_arguments_are_refused_not_forwarded`.
fn refusal(pinned: Option<&str>, args: &Value) -> Option<String> {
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
        Some(Value::String(id)) if id.is_empty() || Some(id.as_str()) == pinned => None,
        Some(other) => Some(format!(
            "index {other} is not this assistant's; omit `index_id` to search its own index"
        )),
    }
}

/// One trusty-search read held to the pinned index.
pub struct SearchScopeTool {
    name: String,
    schema: Value,
    /// The pinned index the server advertises, if any.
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
/// over a registry of the real tools from `scratch`, all sharing the pin read
/// from the first schema that advertises one; a tool with no schema in
/// `scratch` is dropped.
/// Test: `crate::ask::tests::search_scope_tests::another_assistants_index_is_refused_and_nothing_is_forwarded`.
pub(crate) fn wrap(
    scratch: &ToolRegistry,
    kept: Vec<String>,
) -> (Vec<String>, Vec<Arc<dyn ToolExecutor>>) {
    let prefix = composed_name(SEARCH_SERVER, "");
    let (search, plain): (Vec<String>, Vec<String>) =
        kept.into_iter().partition(|name| name.starts_with(&prefix));
    let pinned = Arc::new(
        search
            .iter()
            .filter_map(|name| scratch.schema_for(name))
            .find_map(|schema| pinned_in(&schema)),
    );
    let inner = Arc::new(scratch.gated(&search));
    let wrapped = search
        .into_iter()
        .filter_map(|name| {
            let schema = scratch.schema_for(&name)?;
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
