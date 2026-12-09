//! The ask path's gworkspace MCP tools, forced onto the assistant's bound
//! account (#12453).
//!
//! Why: the owner rule. Any assistant can be bound to any gworkspace account
//! through `[gworkspace] account` in its home `config.toml`, and every
//! gworkspace call runs as that account. Each bridged tool takes an optional
//! `account` argument, and with none trusty-gworkspace falls back to its own
//! default profile; neither a model-chosen account nor that fallback may run.
//! What: [`wrap`] replaces each allowlisted gworkspace tool with a
//! [`GwScopedTool`]. Each call resolves the account through
//! [`forced_account_set`] over the registry's one [`SharedBinding`] (the same
//! binding `send_email` uses) and sets the `account` argument. #12453: with
//! `[gworkspace] accounts` the set holds several accounts; a model-named
//! `account` must be a member (omitted is the primary) or the call refuses
//! with no MCP call. A one-account set overwrites the argument as before. An
//! unset binding, or one that cannot be read, refuses with no MCP call.
//! `list_accounts` answers from the set (primary marked when there are
//! several) and makes no MCP call. A one-account schema loses its `account`
//! property; a larger set offers it as an enum of the set, not required.
//! #13127: `manage_events` runs `action: "list"` only; any other action is
//! refused first, and on a larger set it must name its `account` (required
//! in its schema) rather than run as the primary.
//! Test: `super::tests::gw_scope_tests` — the whole module.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::bound_account::{AccountBinding, AccountSet, forced_account_set};
use super::gw_backend::GWORKSPACE_PROVIDER;
use super::mail::GWORKSPACE_SERVER;
use super::tools::READ_ONLY_MCP_TOOLS;

/// The one account binding of an ask registry: its gworkspace tools and
/// `send_email` all resolve through it.
pub type SharedBinding = Arc<dyn AccountBinding + Send + Sync>;

/// The gworkspace tool that lists accounts; answered from the binding alone.
pub const LIST_ACCOUNTS: &str = "list_accounts";

/// The argument every gworkspace tool reads its profile from.
pub const ACCOUNT_ARG: &str = "account";

/// The refusal text of a call with no usable bound account.
pub const NO_BOUND_ACCOUNT: &str =
    "refused: no usable gworkspace account is bound to this assistant; no gworkspace call was made";

/// The refusal text of a call naming an `account` outside the bound set.
/// #12453: answered before any gworkspace call is made.
pub const ACCOUNT_NOT_IN_SET: &str = "refused: the requested account is not one of this \
     assistant's gworkspace accounts; no gworkspace call was made";

/// The gworkspace tool that reads or writes events by its `action`
/// argument. #13127: an ask may run its `list` action only.
pub const MANAGE_EVENTS: &str = "manage_events";

/// The one `manage_events` action an ask may run (#13127).
pub const LIST_ACTION: &str = "list";

/// The refusal text of a `manage_events` call with no `account` on a binding
/// of several accounts. #13127: never a fall back to the primary.
pub const EVENTS_ACCOUNT_REQUIRED: &str = "refused: manage_events needs an explicit `account`, \
     one of this assistant's gworkspace accounts; no gworkspace call was made";

/// The refusal of a `manage_events` call, or `None` when its action is
/// exactly `list`.
///
/// Why: #13127 — `manage_events` also creates, updates and deletes events,
/// and the allowlist filters by tool name only.
/// What: `Some` (naming the action) for any string action but `list`, and
/// for a missing or non-string action or non-object arguments. There is no
/// error path: anything not exactly `"list"` is refused.
/// Test: `manage_events_refuses_every_action_but_list`.
fn events_action_refusal(args: &Value) -> Option<String> {
    match args.get("action") {
        Some(Value::String(action)) if action == LIST_ACTION => None,
        Some(Value::String(action)) => Some(format!(
            "refused: manage_events action `{action}` is not allowed; only `{LIST_ACTION}` \
             may run; no gworkspace call was made"
        )),
        _ => Some(format!(
            "refused: manage_events needs the string action `{LIST_ACTION}`; \
             no gworkspace call was made"
        )),
    }
}

/// The allowlisted gworkspace tool names, read from [`READ_ONLY_MCP_TOOLS`].
/// Test: `every_allowlisted_gworkspace_tool_is_wrapped`.
pub fn gworkspace_read_tools() -> &'static [&'static str] {
    READ_ONLY_MCP_TOOLS
        .iter()
        .find(|(server, _)| *server == GWORKSPACE_SERVER)
        .map(|(_, tools)| *tools)
        .unwrap_or_default()
}

/// `args` with `account` set to `account`. A model-supplied value is
/// dropped; a non-object `args` becomes an object holding only `account`.
/// Test: `the_model_account_argument_is_overwritten`.
pub fn scoped_args(args: Value, account: &str) -> Value {
    let mut map = match args {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    map.insert(ACCOUNT_ARG.to_string(), json!(account));
    Value::Object(map)
}

/// The account a call runs as, from the model's optional `account` argument.
///
/// Why: #12453 (owner ruling) — an assistant may hold several accounts and
/// the model may pick one of them, never another.
/// What: a one-account set always answers its primary and ignores the
/// argument, as before #12453 (the schema offers none). With more accounts an
/// absent or null argument is the primary, a string naming a member (after
/// trim) is that member, and anything else (a non-member, blank or non-string
/// value) is `None`: the caller refuses and no call is made.
/// Test: `an_account_outside_the_set_is_refused_with_no_call`,
/// `a_member_account_is_forwarded_as_named` (an omitted account is the primary).
fn chosen_account(set: &AccountSet, args: &Value) -> Option<String> {
    if set.names().len() == 1 {
        return Some(set.primary().to_string());
    }
    match args.get(ACCOUNT_ARG) {
        None | Some(Value::Null) => Some(set.primary().to_string()),
        Some(Value::String(name)) => set.contains(name.trim()).then(|| name.trim().to_string()),
        Some(_) => None,
    }
}

/// Replace the `account` property of a bridged tool schema with an enum of
/// `set`, and drop its `required` entry (an omitted account is the primary).
/// Test: `a_multi_account_set_offers_an_account_enum`.
fn offer_account_enum(schema: &mut Value, set: &AccountSet) {
    drop_account_param(schema);
    let Some(properties) = schema
        .pointer_mut("/function/parameters/properties")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    properties.insert(
        ACCOUNT_ARG.to_string(),
        json!({
            "type": "string",
            "enum": set.names(),
            "description": format!(
                "One of this assistant's accounts; omit it for the primary, `{}`.",
                set.primary()
            ),
        }),
    );
}

/// Remove the `account` property, and its `required` entry, from a bridged
/// tool schema, so the model is not offered an argument it cannot set.
fn drop_account_param(schema: &mut Value) {
    let Some(params) = schema.pointer_mut("/function/parameters") else {
        return;
    };
    if let Some(properties) = params.get_mut("properties").and_then(Value::as_object_mut) {
        properties.remove(ACCOUNT_ARG);
    }
    if let Some(required) = params.get_mut("required").and_then(Value::as_array_mut) {
        required.retain(|name| name.as_str() != Some(ACCOUNT_ARG));
    }
}

/// Add `account` to a bridged tool schema's `required` list (#13127).
/// Test: `manage_events_without_an_account_is_refused_or_bound`.
fn require_account(schema: &mut Value) {
    let Some(params) = schema
        .pointer_mut("/function/parameters")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let required = params
        .entry("required")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(list) = required.as_array_mut()
        && !list.iter().any(|name| name.as_str() == Some(ACCOUNT_ARG))
    {
        list.push(json!(ACCOUNT_ARG));
    }
}

/// One allowlisted gworkspace MCP tool that runs only as the bound account.
/// Test: `the_model_account_argument_is_overwritten`,
/// `an_unset_binding_refuses_with_no_mcp_call`.
pub struct GwScopedTool {
    name: String,
    tool: &'static str,
    schema: Value,
    inner: Arc<ToolRegistry>,
    binding: SharedBinding,
    assistant: String,
}

#[async_trait]
impl ToolExecutor for GwScopedTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    /// Resolve the bound account, then answer or forward as that account.
    /// Test: `list_accounts_returns_only_the_bound_account`,
    /// `list_accounts_returns_the_whole_set_with_the_primary_marked`,
    /// `manage_events_refuses_every_action_but_list`,
    /// `manage_events_without_an_account_is_refused_or_bound`.
    async fn execute(&self, args: Value) -> ToolResult {
        // #13127: manage_events runs `list` only, checked before anything else.
        if self.tool == MANAGE_EVENTS
            && let Some(refusal) = events_action_refusal(&args)
        {
            return ToolResult::err(format!("{}: {refusal}", self.name));
        }
        // See #12453: the set is forced; an unset or unreadable binding refuses.
        let set = match forced_account_set(&*self.binding, &self.assistant, GWORKSPACE_PROVIDER) {
            Ok(set) => set,
            Err(e) => return ToolResult::err(format!("{}: {NO_BOUND_ACCOUNT} ({e})", self.name)),
        };
        if self.tool == LIST_ACCOUNTS {
            return ToolResult::ok(accounts_answer(&set).to_string());
        }
        // #13127: with several accounts manage_events must name one; an
        // omitted account is refused, not run as the primary.
        if self.tool == MANAGE_EVENTS
            && set.names().len() > 1
            && matches!(args.get(ACCOUNT_ARG), None | Some(Value::Null))
        {
            return ToolResult::err(format!("{}: {EVENTS_ACCOUNT_REQUIRED}", self.name));
        }
        // #12453: a named account outside the set refuses before any call.
        let Some(account) = chosen_account(&set, &args) else {
            return ToolResult::err(format!("{}: {ACCOUNT_NOT_IN_SET}", self.name));
        };
        // #13138: the tool-call log line names the account the call runs as.
        super::live_state::note_call_account(&account);
        self.inner
            .dispatch(&self.name, scoped_args(args, &account))
            .await
    }
}

/// The `list_accounts` answer for `set`. A one-account set answers
/// `{"name"}` alone, as before #12453; a larger one marks the primary.
fn accounts_answer(set: &AccountSet) -> Value {
    if set.names().len() == 1 {
        return json!({ "accounts": [{ "name": set.primary() }] });
    }
    let rows: Vec<Value> = set
        .names()
        .iter()
        .map(|name| json!({ "name": name, "primary": name == set.primary() }))
        .collect();
    json!({ "accounts": rows })
}

/// Split `kept` into the names registered as-is and the wrapped gworkspace
/// tools.
///
/// What: every allowlisted gworkspace tool in `kept` becomes a
/// [`GwScopedTool`] over a registry of the real tools from `scratch`, bound
/// through `binding` for `assistant`. A gworkspace tool with no schema in
/// `scratch` is dropped, never registered bare.
/// Test: `every_allowlisted_gworkspace_tool_is_wrapped`.
pub(crate) fn wrap(
    scratch: &ToolRegistry,
    kept: Vec<String>,
    binding: &SharedBinding,
    assistant: &str,
) -> (Vec<String>, Vec<Arc<dyn ToolExecutor>>) {
    let gworkspace: Vec<(String, &'static str)> = gworkspace_read_tools()
        .iter()
        .map(|tool| (composed_name(GWORKSPACE_SERVER, tool), *tool))
        .filter(|(name, _)| kept.contains(name))
        .collect();
    let plain = kept
        .into_iter()
        .filter(|name| !gworkspace.iter().any(|(wrapped, _)| wrapped == name))
        .collect();
    let names: Vec<String> = gworkspace.iter().map(|(name, _)| name.clone()).collect();
    let inner = Arc::new(scratch.gated(&names));
    // #12453: the schema offers an enum only for a set of two or more; a
    // binding that cannot be read drops the property, and every call refuses.
    let offered = forced_account_set(&**binding, assistant, GWORKSPACE_PROVIDER)
        .ok()
        .filter(|set| set.names().len() > 1);
    let wrapped = gworkspace
        .into_iter()
        .filter_map(|(name, tool)| {
            let mut schema = scratch.schema_for(&name)?;
            match &offered {
                Some(set) => offer_account_enum(&mut schema, set),
                None => drop_account_param(&mut schema),
            }
            // #13127: execute refuses manage_events without an account here.
            if offered.is_some() && tool == MANAGE_EVENTS {
                require_account(&mut schema);
            }
            let wrapped: Arc<dyn ToolExecutor> = Arc::new(GwScopedTool {
                name,
                tool,
                schema,
                inner: Arc::clone(&inner),
                binding: Arc::clone(binding),
                assistant: assistant.to_string(),
            });
            Some(wrapped)
        })
        .collect();
    (plain, wrapped)
}
