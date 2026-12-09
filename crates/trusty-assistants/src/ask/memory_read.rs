//! The ask engine's trusty-memory read tools, held to the instance's own
//! palace (#12453 M42).
//!
//! Why: the operator's trusty-memory server holds every assistant's palace and
//! takes the palace from its caller, so an unwrapped read lets one instance
//! list or recall another's. The check sits on the ask side, like
//! [`super::slack_read`]; trusty-memory keeps its behaviour for every other
//! consumer.
//! What: [`MEMORY_READ_TOOLS`] are the reads that take a `palace` argument.
//! [`wrap`] registers each as a [`MemoryReadTool`] that refuses, before the
//! call, any other palace (fan-out palaces included), refuses any other
//! palace-selecting argument, and inserts the own palace when none is given.
//! [`own_palace_of`] resolves that palace by the one rule,
//! [`crate::assistants::own_palace_for`]; when it cannot, every memory read is
//! refused, never forwarded unscoped.
//! Test: `super::tests::memory_read_tests` — the whole module.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use crate::assistants::{AssistantHome, memory_policy, own_palace_for, read_memory_config};
use crate::memory::MemoryScope;

/// The `servers.toml` name of the trusty-memory MCP server.
pub const MEMORY_SERVER: &str = "trusty-memory";

/// The recall read; the ask prompt names it (#12453).
pub const MEMORY_RECALL: &str = "memory_recall";

/// The trusty-memory reads an ask may call; each takes `palace`.
///
/// Why: `memory_recall_all` and `palace_list` cross palaces by design, and
/// `get_prompt_context` and `list_prompt_facts` read facts gathered from every
/// palace with no palace argument, so none of the four can be held to one.
/// Test: `super::tests::memory_read_tests::cross_palace_memory_reads_are_not_offered`.
pub const MEMORY_READ_TOOLS: &[&str] = &[
    MEMORY_RECALL,
    "memory_list",
    "kg_query",
    "kg_list_subjects",
    "palace_info",
];

/// The instance's own palace, or why it cannot be resolved.
///
/// What: [`own_palace_for`] — the palace the memory tools use too (#12453
/// M47) — validated by [`MemoryScope::new`]. `[memory] fan_out` is not read:
/// an ask reads its own palace only.
/// Test: `super::tests::memory_read_tests::every_memory_read_is_held_to_the_own_palace`,
/// `super::tests::memory_read_tests::an_unresolvable_own_palace_refuses_every_memory_read`,
/// `super::tests::memory_read_tests::a_foreign_palace_is_refused_on_the_bound_registry_path`.
pub fn own_palace_of(home: &AssistantHome) -> Result<String, String> {
    own_palace_in(&crate::agents::agents_dir_candidates(), home)
}

/// [`own_palace_of`] against explicit agent dirs; an `agent.toml` that exists
/// but does not parse is an error, never "no bindings" (#12453 M47); a palace
/// another instance claims is refused, as the write path does.
/// Test: `super::tests::memory_write_tests::a_malformed_agent_toml_refuses_the_own_palace`,
/// `super::tests::memory_write_tests::two_homes_sharing_a_palace_get_no_memory_read`.
pub(crate) fn own_palace_in(dirs: &[PathBuf], home: &AssistantHome) -> Result<String, String> {
    let stores = crate::stores::binding::load_stores_strict(dirs, home.id().as_str())?;
    let config = read_memory_config(home);
    // #12453 M47: one rule with the tools; no `bind_automatic` precondition.
    let (own, _) = own_palace_for(home, stores.as_ref().and_then(|s| s.primary()), &config)
        .map_err(|e| e.to_string())?;
    let own = MemoryScope::new(&own)
        .map(|scope| scope.as_str().to_string())
        .map_err(|e| e.to_string())?;
    // #12453 M47: a shared palace is refused for reads as for writes.
    let root = home
        .path()
        .parent()
        .ok_or("the assistant home has no root directory")?;
    let instances = crate::assistants::discover_instances(dirs);
    memory_policy::ensure_unshared(dirs, &instances, root, home.id().as_str(), &own)
        .map(|()| own)
        .map_err(|e| e.to_string())
}

/// `args` with the palace forced to `own`, or why the call is refused.
/// Test: `super::tests::memory_read_tests::every_memory_read_is_held_to_the_own_palace`.
fn scoped_args(own: &str, mut args: Value) -> Result<Value, String> {
    if args.is_null() {
        args = json!({});
    }
    let map = args
        .as_object_mut()
        .ok_or("refused: memory arguments must be an object")?;
    // #12453 M42: no second way to name a palace.
    if let Some(key) = map
        .keys()
        .find(|k| *k != "palace" && (k.contains("palace") || *k == "namespace"))
    {
        return Err(format!(
            "refused: `{key}` is not accepted; this assistant reads only its own palace `{own}`"
        ));
    }
    match map.get("palace") {
        None | Some(Value::Null) => {
            map.insert("palace".into(), json!(own));
        }
        Some(Value::String(palace)) if palace == own => {}
        Some(other) => {
            return Err(format!(
                "refused: palace {other} is not this assistant's; it reads only its own \
                 palace `{own}`"
            ));
        }
    }
    Ok(args)
}

/// One trusty-memory read held to the own palace.
pub struct MemoryReadTool {
    name: String,
    schema: Value,
    /// The own palace, or why it could not be resolved.
    own: Arc<Result<String, String>>,
    /// The real trusty-memory read tools.
    inner: Arc<ToolRegistry>,
}

#[async_trait]
impl ToolExecutor for MemoryReadTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    /// Refuse without an own palace or with another palace; else forward.
    /// Test: `super::tests::memory_read_tests` — the whole module.
    async fn execute(&self, args: Value) -> ToolResult {
        let own = match self.own.as_ref() {
            Ok(own) => own,
            Err(reason) => {
                return ToolResult::err(format!(
                    "refused: this assistant's own palace cannot be resolved ({reason}); \
                     memory reads are unavailable"
                ));
            }
        };
        match scoped_args(own, args) {
            Ok(args) => self.inner.dispatch(&self.name, args).await,
            Err(reason) => ToolResult::err(reason),
        }
    }
}

/// Split `kept` into the names registered as-is and the wrapped memory reads.
///
/// What: every [`MEMORY_READ_TOOLS`] entry in `kept` becomes a
/// [`MemoryReadTool`] over a registry of the real tools from `scratch`, all
/// sharing `own`; a tool with no schema in `scratch` is dropped.
/// Test: `super::tests::memory_read_tests::every_memory_read_is_held_to_the_own_palace`.
pub(crate) fn wrap(
    scratch: &ToolRegistry,
    kept: Vec<String>,
    own: Result<String, String>,
) -> (Vec<String>, Vec<Arc<dyn ToolExecutor>>) {
    let memory: Vec<String> = MEMORY_READ_TOOLS
        .iter()
        .map(|tool| composed_name(MEMORY_SERVER, tool))
        .filter(|name| kept.contains(name))
        .collect();
    let plain = kept
        .into_iter()
        .filter(|name| !memory.contains(name))
        .collect();
    let inner = Arc::new(scratch.gated(&memory));
    let own = Arc::new(own);
    let wrapped = memory
        .into_iter()
        .filter_map(|name| {
            let schema = scratch.schema_for(&name)?;
            let tool: Arc<dyn ToolExecutor> = Arc::new(MemoryReadTool {
                name,
                schema,
                own: Arc::clone(&own),
                inner: Arc::clone(&inner),
            });
            Some(tool)
        })
        .collect();
    (plain, wrapped)
}
