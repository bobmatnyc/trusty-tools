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
//! #13470: an own palace that does not exist yet (the assistant never saved)
//! reads as empty ([`NO_MEMORIES_YET`]); the read creates nothing.
//! #13439: every other error reaches the model through [`plain_error`].
//! #13523: a successful recall keeps only the hits whose `palace_id` is the
//! own palace ([`super::own_hits`]).
//! #13432: a list always asks to hide retired drawers and is refused unless
//! the daemon echoes that it did; a recall never asks for superseded facts.
//! Test: `super::tests::memory_read_tests` — the whole module.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::own_hits::Held;
use crate::assistants::{AssistantHome, memory_policy, own_palace_for, read_memory_config};
use crate::memory::MemoryScope;
use crate::tools::assistant_memory::args::hid_retired;

/// The `servers.toml` name of the trusty-memory MCP server.
pub const MEMORY_SERVER: &str = "trusty-memory";

/// The recall read; the ask prompt names it (#12453).
pub const MEMORY_RECALL: &str = "memory_recall";

/// The trusty-memory reads an ask may call; each takes `palace`.
///
/// Why: `memory_recall_all` and `palace_list` cross palaces by design, and
/// `get_prompt_context` and `list_prompt_facts` read facts gathered from every
/// palace with no palace argument, so none of the four can be held to one.
/// #13470: `palace_info` probes the palace rather than reading memories, and
/// its "not found" became the model's "the palace ID is being rejected".
/// Test: `super::tests::memory_read_tests::cross_palace_memory_reads_are_not_offered`,
/// `super::tests::memory_read_tests::palace_probing_tools_are_not_offered`.
pub const MEMORY_READ_TOOLS: &[&str] =
    &[MEMORY_RECALL, "memory_list", "kg_query", "kg_list_subjects"];

/// What a read of an own palace that does not exist yet answers (#13470).
pub const NO_MEMORIES_YET: &str = r#"{"results":[],"note":"Nothing is saved in memory yet."}"#;

/// The lead of a read the ask refused before the call (#13439).
const READ_REFUSED: &str = "That memory read was not allowed, so nothing was read.";
/// The lead of a read, or a write, without a resolvable own memory (#13439).
pub(crate) const MEMORY_UNAVAILABLE: &str =
    "I couldn't reach my memory just now, so I can't use it for this.";
/// The lead of a read the memory server failed (#13439).
pub(crate) const READ_FAILED: &str =
    "Something went wrong while reading my memory, so I couldn't check what is saved.";

/// A memory tool error the model can repeat as it stands.
///
/// Why: #13439 — raw errors named the palace, a drawer or a JSON-RPC code,
/// and the model copied them into its reply.
/// What: the result is `lead` alone, one plain sentence; the raw `detail`
/// (ids, reason, daemon error) goes to the tracing log only (#13439).
/// Test: `super::tests::memory_read_tests::a_failed_or_refused_memory_read_leads_plainly_and_logs_the_details`,
/// `super::tests::memory_write_tests::a_failed_or_refused_memory_write_leads_plainly_and_logs_the_details`,
/// `super::tests::memory_forget_tests::a_refused_forget_leads_plainly_and_logs_the_details`.
pub(crate) fn plain_error(tool: &str, lead: &str, detail: &str) -> ToolResult {
    tracing::warn!(tool = %tool, detail = %detail, "ask: memory tool error");
    // #13439: logs only; the model sees plain words.
    ToolResult::err(lead)
}

/// An own palace the sharing check accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnPalace {
    /// The name the reads request.
    pub name: String,
    /// The id that name reached when it was checked, the only palace whose
    /// recall hits are the assistant's own (#13550).
    pub reached: String,
}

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

/// [`own_palace_of`] with the palace its name reached (#13550), for [`wrap`].
/// Test: `super::tests::memory_read_tests::every_memory_read_is_held_to_the_own_palace`.
pub(crate) fn checked_palace_of(home: &AssistantHome) -> Result<OwnPalace, String> {
    checked_palace_in(&crate::agents::agents_dir_candidates(), home)
}

/// The name [`checked_palace_in`] accepts.
/// Test: `super::tests::memory_write_tests::two_homes_sharing_a_palace_get_no_memory_read`.
pub(crate) fn own_palace_in(dirs: &[PathBuf], home: &AssistantHome) -> Result<String, String> {
    checked_palace_in(dirs, home).map(|own| own.name)
}

/// [`checked_palace_of`] against explicit agent dirs; an `agent.toml` that exists
/// but does not parse is an error, never "no bindings" (#12453 M47); a palace
/// another instance claims is refused, as the write path does.
/// Test: `super::tests::memory_write_tests::a_malformed_agent_toml_refuses_the_own_palace`,
/// `super::tests::memory_write_tests::two_homes_sharing_a_palace_get_no_memory_read`.
pub(crate) fn checked_palace_in(
    dirs: &[PathBuf],
    home: &AssistantHome,
) -> Result<OwnPalace, String> {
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
        .map(|reached| OwnPalace { name: own, reached })
        .map_err(|e| e.to_string())
}

/// The reads sent the approved palace id rather than the name (#13892): those
/// the hit filter ([`MemoryReadTool::own_hits_only`]) cannot hold.
///
/// Why: the daemon resolves a name through its alias file at each call, so a
/// name re-pointed mid-turn reaches another palace.
const HELD_BY_ID: &[&str] = super::own_hits::NOT_HIT_LISTS;

/// Whether the approved id `reached` has a store of its own on disk (#13892).
///
/// Why: a name with no `palace.json` is resolved through the daemon's alias
/// file at each call, so an alias created or re-pointed at any moment before
/// the daemon resolves it redirects the read; a check of the alias just
/// before the call cannot close that window, and the [`HELD_BY_ID`] reads have
/// no hit filter. A name with a store is never redirected.
/// What: whether `<registry>/<reached>/palace.json` exists in the registry of
/// the daemon the reads dial; a registry or file that cannot be read is an
/// error.
/// Test: `crate::assistants::memory_policy::alias_tests::a_list_with_no_own_store_never_sends_the_name`,
/// `crate::assistants::memory_policy::alias_tests::a_kg_query_with_no_own_store_never_sends_the_name`,
/// `crate::assistants::memory_policy::alias_tests::a_kg_subject_list_with_no_own_store_never_sends_the_name`.
fn own_store_exists(reached: &str) -> Result<bool, String> {
    let registry = crate::assistants::memory_policy::palace_registry()
        .map_err(|e| format!("refused: the palace registry cannot be found ({e:#})"))?;
    registry
        .join(reached)
        .join("palace.json")
        .try_exists()
        .map_err(|e| format!("refused: palace `{reached}` cannot be checked ({e})"))
}

/// `args` of read `tool` (its bare name) with the palace forced to `own`, or
/// why the call is refused. #13432: a list always hides retired drawers and a
/// recall never asks for superseded ones, whatever the model sent.
/// #13892: a [`HELD_BY_ID`] read also accepts the approved id and is sent it.
/// Test: `super::tests::memory_read_tests::every_memory_read_is_held_to_the_own_palace`,
/// `super::tests::memory_read_tests::a_wrapped_list_hides_retired_and_a_recall_cannot_opt_back_in`,
/// `super::tests::memory_read_tests::a_list_or_kg_read_naming_another_palace_is_refused`,
/// `super::tests::memory_read_tests::a_list_or_kg_read_naming_no_palace_reaches_the_approved_id`,
/// `super::tests::memory_read_tests::a_list_or_kg_read_naming_the_approved_palace_reaches_the_approved_id`.
fn scoped_args(palace: &OwnPalace, tool: &str, mut args: Value) -> Result<Value, String> {
    let own = palace.name.as_str();
    // #13892: the approved id, never the re-pointable name, for these reads.
    let by_id = HELD_BY_ID.contains(&tool);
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
        Some(Value::String(named)) if named == own => {}
        // #13892: the approved id names the approved palace too.
        Some(Value::String(named)) if by_id && *named == palace.reached => {}
        Some(other) => {
            return Err(format!(
                "refused: palace {other} is not this assistant's; it reads only its own \
                 palace `{own}`"
            ));
        }
    }
    if by_id {
        // #13892: send the approved id, as the issue suggests.
        map.insert("palace".into(), json!(palace.reached));
    }
    match tool {
        // #13432: the model cannot turn the hide off.
        "memory_list" => {
            map.insert("hide_retired".into(), json!(true));
        }
        // #13432: forced off, not stripped, so it holds whatever the daemon default is.
        MEMORY_RECALL => {
            map.insert("include_superseded".into(), json!(false));
        }
        _ => {}
    }
    Ok(args)
}

/// Whether `message` is trusty-memory's "palace not found" for `own` itself.
///
/// Why: #13470 — the palace is created on the first save, so a read before
/// it answers `-32004 palace not found: <own>`; that is "no memories", not a
/// fault. Any other palace's absence, or any other error, is not matched.
/// Test: `super::tests::memory_read_tests::a_read_of_an_own_palace_not_yet_created_finds_no_memories`,
/// `super::tests::memory_read_tests::other_memory_errors_still_reach_the_model_as_errors`.
fn is_own_palace_missing(message: &str, own: &str) -> bool {
    const MARKER: &str = "palace not found: ";
    message.match_indices(MARKER).any(|(at, _)| {
        let Some(tail) = message[at + MARKER.len()..].strip_prefix(own) else {
            return false;
        };
        // An id character after `own` names a longer, different palace.
        !tail.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    })
}

/// One trusty-memory read held to the own palace.
pub struct MemoryReadTool {
    name: String,
    schema: Value,
    /// The own palace, or why it could not be resolved.
    own: Arc<Result<OwnPalace, String>>,
    /// The real trusty-memory read tools.
    inner: Arc<ToolRegistry>,
}

impl MemoryReadTool {
    /// `result` of a successful read, held to `own` when it is a hit list.
    ///
    /// Why: #13523 — a recall folds in rulings from other palaces.
    /// #13550: a recall the daemon resolved to another palace than the one the
    /// sharing check approved keeps no hit.
    /// What: a read named in [`super::own_hits::NOT_HIT_LISTS`] passes
    /// unchanged; any other keeps only own hits, logging the dropped counts
    /// (never hit content) at warn. A result it cannot read is
    /// [`READ_FAILED`], its text not logged.
    /// Test: `super::tests::memory_read_tests::a_folded_ruling_from_another_palace_never_reaches_the_assistant`,
    /// `super::tests::memory_read_tests::reads_that_return_no_recall_hits_pass_through_unfiltered`,
    /// `crate::assistants::memory_policy::alias_tests::an_alias_repointed_after_the_check_returns_none_of_that_palaces_hits`.
    fn own_hits_only(&self, own: &OwnPalace, result: ToolResult) -> ToolResult {
        if !super::own_hits::is_hit_list(&self.name) {
            return result;
        }
        let held = Held {
            palace: &own.name,
            reaches: Some(&own.reached),
        };
        match super::own_hits::keep_own(held, result.content()) {
            Ok((page, dropped)) => {
                if dropped.foreign + dropped.unattributed > 0 {
                    tracing::warn!(
                        tool = %self.name,
                        foreign = dropped.foreign,
                        unattributed = dropped.unattributed,
                        "#13523: ask: memory read dropped hits not from the own palace"
                    );
                }
                ToolResult::ok(page)
            }
            // #13523: fail closed; the raw result is neither shown nor logged.
            Err(reason) => plain_error(&self.name, READ_FAILED, reason),
        }
    }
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
    /// A missing own palace reads as [`NO_MEMORIES_YET`] (#13470); every
    /// other error is a [`plain_error`] (#13439). #13523: a recall-hit
    /// result keeps only own-palace hits ([`super::own_hits::keep_own`]).
    /// Test: `super::tests::memory_read_tests` — the whole module.
    async fn execute(&self, args: Value) -> ToolResult {
        let own = match self.own.as_ref() {
            Ok(own) => own,
            Err(reason) => {
                let detail = format!(
                    "refused: this assistant's own palace cannot be resolved ({reason}); \
                     memory reads are unavailable"
                );
                return plain_error(&self.name, MEMORY_UNAVAILABLE, &detail);
            }
        };
        let tool = self.name.rsplit("__").next().unwrap_or(&self.name);
        match scoped_args(own, tool, args) {
            Ok(args) => {
                // #13892: no store of its own, so no name the daemon may redirect.
                if HELD_BY_ID.contains(&tool) {
                    match own_store_exists(&own.reached) {
                        Ok(true) => {}
                        // #13470: an own palace not created yet holds nothing.
                        Ok(false) => return ToolResult::ok(NO_MEMORIES_YET),
                        Err(detail) => return plain_error(&self.name, READ_REFUSED, &detail),
                    }
                }
                let result = self.inner.dispatch(&self.name, args).await;
                if !result.is_error() && tool == "memory_list" {
                    // #13432: fail closed on a daemon that did not hide retired drawers.
                    let reply = serde_json::from_str(result.content()).unwrap_or(Value::Null);
                    if let Err(detail) = hid_retired(&reply) {
                        return plain_error(&self.name, READ_FAILED, &detail);
                    }
                }
                if !result.is_error() {
                    // #13523: another palace's hits never reach the assistant.
                    return self.own_hits_only(own, result);
                }
                // #13470: no palace until the first save; a read finds nothing.
                // #13892: a held-by-id read names the approved id instead.
                if is_own_palace_missing(result.content(), &own.name)
                    || is_own_palace_missing(result.content(), &own.reached)
                {
                    return ToolResult::ok(NO_MEMORIES_YET);
                }
                // #13439: a plain lead the model can repeat; the raw error is logged.
                plain_error(&self.name, READ_FAILED, result.content())
            }
            Err(reason) => plain_error(&self.name, READ_REFUSED, &reason),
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
    own: Result<OwnPalace, String>,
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
