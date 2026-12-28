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
//! #14051: a list never shows a drawer of the write-only `prompts` room.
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
use crate::tools::assistant_memory::daemon as prompts;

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
    ask_palace_in(&crate::agents::agents_dir_candidates(), home)
}

/// The name [`ask_palace_in`] accepts.
/// Test: `super::tests::memory_write_tests::two_homes_sharing_a_palace_get_no_memory_read`.
pub(crate) fn own_palace_in(dirs: &[PathBuf], home: &AssistantHome) -> Result<String, String> {
    ask_palace_in(dirs, home).map(|own| own.name)
}

/// The palace an ask of `home` may read and write: the one
/// [`checked_palace_in`] accepts, unless another home is bound to it.
///
/// Why: #14335 — [`checked_palace_in`] sees only the assistants with an agent
/// config, so an ask used a palace bound to any other home.
/// What: adds [`memory_policy::is_bound_elsewhere`], the memory browser's rule
/// (#14068). A claim that cannot be known refuses too. The texts are logged:
/// none names a palace, and that of an unknown claim names the faulty home.
/// Test: `super::tests::memory_read_tests::a_palace_bound_to_another_home_refuses_every_memory_read`,
/// `super::tests::memory_read_tests::an_unreadable_binding_of_another_home_refuses_every_memory_read`,
/// `super::tests::memory_read_tests::the_own_palace_is_read_beside_another_home`,
/// `super::tests::memory_write_tests::a_palace_bound_to_another_home_gets_no_memory_write`,
/// `super::tests::memory_forget_tests::a_queued_forget_in_a_palace_bound_to_another_home_removes_nothing`.
fn ask_palace_in(dirs: &[PathBuf], home: &AssistantHome) -> Result<OwnPalace, String> {
    let own = checked_palace_in(dirs, home)?;
    match memory_policy::is_bound_elsewhere(dirs, home, &[&own.name, &own.reached]) {
        Ok(false) => Ok(own),
        Ok(true) => Err("another assistant is bound to it".into()),
        // #14335: logged, so the owner finds the faulty home.
        Err(unknown) => Err(unknown),
    }
}

/// The palace of `home` by the memory tools' rule; an `agent.toml` that exists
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

/// The trusty-memory read that lists the palaces with a store of their own;
/// the wrapper calls it, the model is never offered it (#13892).
const PALACE_LIST: &str = "palace_list";

/// Whether `reply`, a `palace_list` answer, lists `reached` (#13892).
///
/// What: `reply` must be a JSON object whose `palaces` is an array; anything
/// else is an error, never "not listed".
/// Test: `super::tests::memory_read_tests::whether_the_own_store_exists_is_asked_of_the_daemon_the_reads_dial`.
fn lists_palace(reply: &str, reached: &str) -> Result<bool, String> {
    let reply: Value = serde_json::from_str(reply)
        .map_err(|e| format!("refused: the palace list is not JSON ({e})"))?;
    let palaces = reply
        .get("palaces")
        .and_then(Value::as_array)
        .ok_or("refused: the palace list has no `palaces` array")?;
    Ok(palaces.iter().any(|p| p.as_str() == Some(reached)))
}

/// The reads sent the approved palace id rather than the name (#13892): those
/// the hit filter ([`MemoryReadTool::own_hits_only`]) cannot hold.
///
/// Why: the daemon resolves a name through its alias file at each call, so a
/// name re-pointed mid-turn reaches another palace.
const HELD_BY_ID: &[&str] = super::own_hits::NOT_HIT_LISTS;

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
// #14052: shared with the bound tools' own-palace reads.
pub(crate) fn is_own_palace_missing(message: &str, own: &str) -> bool {
    const MARKER: &str = "palace not found: ";
    message.match_indices(MARKER).any(|(at, _)| {
        let Some(tail) = message[at + MARKER.len()..].strip_prefix(own) else {
            return false;
        };
        // An id character after `own` names a longer, different palace.
        !tail.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    })
}

/// `text`, a memory reply, as JSON; an error when it is not (#14051).
fn parsed(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("refused: the memory list is not JSON ({e})"))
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
    /// Whether the daemon the reads dial has a store for the approved id
    /// `reached` (#13892).
    ///
    /// Why: an id with no `palace.json` is resolved through the daemon's alias
    /// file at each call, so an alias created or re-pointed before the daemon
    /// resolves it redirects the read, and the [`HELD_BY_ID`] reads have no hit
    /// filter. An id with a store is never redirected. The answer must come
    /// from the daemon the read is sent to: a registry this process derives
    /// can belong to another daemon, as with `TRUSTY_MEMORY_SOCKET`, which the
    /// stdio bridge does not read, or a server entry with its own environment.
    /// What: calls that server's `palace_list` through [`Self::inner`]; whether
    /// it lists `reached`. A missing tool, a failed call or an unreadable
    /// answer is an error.
    /// Test: `super::tests::memory_read_tests::whether_the_own_store_exists_is_asked_of_the_daemon_the_reads_dial`,
    /// `super::tests::memory_read_tests::a_list_or_kg_read_is_refused_when_the_daemon_cannot_list_its_palaces`,
    /// `crate::assistants::memory_policy::alias_tests::a_list_with_no_own_store_never_sends_the_name`.
    async fn own_store_exists(&self, reached: &str) -> Result<bool, String> {
        let probe = composed_name(MEMORY_SERVER, PALACE_LIST);
        let listed = self.inner.dispatch(&probe, json!({})).await;
        if listed.is_error() {
            return Err(format!(
                "refused: the palace list failed ({})",
                listed.content()
            ));
        }
        lists_palace(listed.content(), reached)
    }

    /// A `memory_list` of `args` with no drawer of the write-only prompts room.
    ///
    /// Why: #14051 — trusty-memory leaves that room out of recall only, and an
    /// own palace may be the prompt-capture palace.
    /// What: asks the daemon to leave the room out ([`prompts::probe_args`],
    /// #14324). When it did, the asked list is sent with the exclusion, which
    /// holds in every wing. When it did not, or that list failed, is unreadable
    /// or has no echo: lists the room's drawers in the same palace
    /// ([`prompts::lookup_args`], the default wing's room), then the asked list
    /// [`prompts::widened`] by their count, without them
    /// ([`prompts::drop_prompts`]). A failed call there is returned as it
    /// stands, for [`Self::execute`]'s error handling; a reply that is cut or
    /// cannot be read is an `Err`, never a list with prompts in it or an empty
    /// one. The second read uses the same connection: an oversized reply line
    /// is discarded and the client stays usable.
    /// Test: `super::tests::prompts_room_tests::a_wrapped_list_never_returns_a_prompts_drawer`,
    /// `super::tests::prompts_room_tests::a_wrapped_list_with_an_unreadable_lookup_lists_nothing`,
    /// `super::tests::prompts_room_tests::a_wrapped_list_on_a_cut_lookup_lists_nothing`,
    /// `super::tests::exclude_room_tests::a_wrapped_list_never_reads_an_oversized_prompts_room`,
    /// `super::tests::exclude_room_tests::an_oversized_reply_falls_back_on_the_same_connection`.
    async fn list_outside_prompts(&self, args: Value) -> Result<ToolResult, String> {
        let list = |args: Value| self.inner.dispatch(&self.name, args);
        let probe = list(prompts::probe_args(&args["palace"])).await;
        let mut lookup = if !probe.is_error() {
            Some(parsed(probe.content())?)
        } else if prompts::refused_exclusion(probe.content()) {
            None
        } else {
            return Ok(probe);
        };
        if lookup.as_mut().is_some_and(prompts::left_out) {
            lookup = None;
            let own = list(prompts::without_prompts(args.clone())).await;
            if !own.is_error()
                && let Ok(mut page) = parsed(own.content())
                && prompts::left_out(&mut page)
            {
                return Ok(ToolResult::ok(page.to_string()));
            }
        }
        let lookup = match lookup {
            Some(reply) => reply,
            None => {
                let reply = list(prompts::lookup_args(&args["palace"])).await;
                if reply.is_error() {
                    return Ok(reply);
                }
                parsed(reply.content())?
            }
        };
        let excluded = prompts::prompt_ids(&lookup)?;
        let (args, asked) = prompts::widened(args, excluded.len());
        let result = list(args).await;
        if result.is_error() || excluded.is_empty() {
            return Ok(result);
        }
        let mut page = parsed(result.content())?;
        // #14051: a page the daemon cut is an error, not a short list.
        prompts::drop_prompts(&mut page, &excluded, &asked)?;
        Ok(ToolResult::ok(page.to_string()))
    }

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
                // #13892: no store of its own, so no name the daemon may redirect;
                // asked of the daemon the read is sent to, not of a local registry.
                if HELD_BY_ID.contains(&tool) {
                    match self.own_store_exists(&own.reached).await {
                        Ok(true) => {}
                        // #13470: an own palace not created yet holds nothing.
                        Ok(false) => return ToolResult::ok(NO_MEMORIES_YET),
                        Err(detail) => return plain_error(&self.name, READ_REFUSED, &detail),
                    }
                }
                // #14051: the write-only prompts room is never listed.
                let result = if tool != "memory_list" {
                    self.inner.dispatch(&self.name, args).await
                } else if prompts::names_prompts_room(&args) {
                    return ToolResult::ok(prompts::PROMPTS_NOT_LISTED);
                } else {
                    match self.list_outside_prompts(args).await {
                        Ok(result) => result,
                        Err(detail) => return plain_error(&self.name, READ_FAILED, &detail),
                    }
                };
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
/// [`MemoryReadTool`] over a registry of the real tools from `scratch` (with
/// `palace_list`, for the own-store check, #13892), all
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
    // #13892: the inner registry also holds `palace_list`, for the own-store
    // check only; it is never wrapped, so the model is never offered it.
    let mut held = memory.clone();
    held.push(composed_name(MEMORY_SERVER, PALACE_LIST));
    let inner = Arc::new(scratch.gated(&held));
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
