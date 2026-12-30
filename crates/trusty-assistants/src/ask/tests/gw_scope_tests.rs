//! Every gworkspace tool of an ask runs as the bound account (#12453).
//!
//! Why: the owner rule. The `[gworkspace] account` binding is forced on
//! every read and on `send_email`; an unset binding refuses with no call.
//! Every gworkspace tool here is a recording stub; no MCP server runs.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::mcp::{McpToolSet, composed_name};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::{bound_to, empty_servers, grant_send_email, instance, owner_turn, tool_names, unbound};
use crate::ask::agenda_tool::AGENDA_TOOLS;
use crate::ask::availability_tool::AVAILABILITY_TOOLS;
use crate::ask::bound_account::{AccountBinding, AccountError, AccountSet};
use crate::ask::calendar::CALENDAR_TOOLS;
use crate::ask::conflicts::CONFLICTS_TOOLS;
use crate::ask::gw_scope::{
    ACCOUNT_NOT_IN_SET, LIST_ACCOUNTS, NO_BOUND_ACCOUNT, SharedBinding, gworkspace_read_tools,
    scoped_args,
};
use crate::ask::mail::GWORKSPACE_SERVER;
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::tasks::TASKS_TOOLS;
use crate::ask::tools::{
    READ_ONLY_MCP_TOOLS, build_registry, build_registry_bound, read_only_view,
};
use crate::ask::workspace_edit::WORKSPACE_EDIT_TOOLS;
use crate::ask::{AskOrigin, SEND_EMAIL_TOOL_NAME};
use crate::channels::accounts::ConfigAccountBinding;
use crate::handoff::architect::ask_thread_id;

/// The account the tests bind.
const BOUND: &str = "bound@example.com";
/// The account a model tries to steer a call to.
const STEERED: &str = "owner@example.com";
/// The owner's message asking for a draft.
const ASK: &str = "Email bob about lunch";

/// Every call the stubs received: `(tool, args)`.
type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// A bridged gworkspace tool stand-in whose schema offers `account`.
struct Recorder {
    name: String,
    calls: Calls,
}

#[async_trait]
impl ToolExecutor for Recorder {
    fn name(&self) -> &str {
        &self.name
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name, "parameters": {
            "type": "object",
            "properties": { "account": { "type": "string" }, "query": { "type": "string" } },
            "required": ["account", "query"],
        } } })
    }
    async fn execute(&self, args: Value) -> ToolResult {
        self.calls
            .lock()
            .expect("lock")
            .push((self.name.clone(), args));
        ToolResult::ok("{}")
    }
}

/// The composed names of every allowlisted gworkspace tool.
fn composed_gworkspace() -> Vec<String> {
    gworkspace_read_tools()
        .iter()
        .map(|tool| composed_name(GWORKSPACE_SERVER, tool))
        .collect()
}

/// The ask view over recording stubs for every allowlisted gworkspace tool.
fn view(binding: &SharedBinding) -> (ToolRegistry, Calls) {
    let calls: Calls = Arc::default();
    let mut scratch = ToolRegistry::new();
    let loaded = composed_gworkspace();
    for name in &loaded {
        scratch.register(Arc::new(Recorder {
            name: name.clone(),
            calls: Arc::clone(&calls),
        }));
    }
    let (registry, _) = read_only_view(&scratch, &loaded, binding, "izzie", Ok("izzie".into()));
    (registry, calls)
}

/// Every recorded call.
fn recorded(calls: &Calls) -> Vec<(String, Value)> {
    calls.lock().expect("lock").clone()
}

/// The error text of a call that must be refused.
async fn refused(registry: &ToolRegistry, name: &str, args: Value) -> String {
    match registry.dispatch(name, args).await {
        ToolResult::Error { message, .. } => message,
        ToolResult::Success { text, .. } => panic!("{name} ran without a bound account: {text}"),
    }
}

/// The exhaustive check: each name on the gworkspace allowlist is registered,
/// and with no binding each one refuses without reaching the stub, so none
/// is registered bare. A new allowlisted name without a wrapper fails here.
#[tokio::test]
async fn every_allowlisted_gworkspace_tool_is_wrapped() {
    let listed = READ_ONLY_MCP_TOOLS
        .iter()
        .find(|(server, _)| *server == GWORKSPACE_SERVER)
        .map(|(_, tools)| *tools)
        .expect("gworkspace is on the allowlist");
    assert_eq!(gworkspace_read_tools(), listed);
    assert!(!listed.is_empty());

    let (registry, calls) = view(&unbound());
    let mut expected = composed_gworkspace();
    expected.sort();
    assert_eq!(tool_names(&registry), expected);
    for name in &expected {
        // #13127: `action` passes manage_events' own check to reach the binding.
        let args = json!({ "account": STEERED, "action": "list" });
        let message = refused(&registry, name, args).await;
        assert!(message.contains(NO_BOUND_ACCOUNT), "{name}: {message}");
        let schema = registry.schema_for(name).expect("schema");
        let params = &schema["function"]["parameters"];
        assert!(params["properties"].get("account").is_none(), "{name}");
        assert_eq!(params["required"], json!(["query"]), "{name}");
    }
    assert!(recorded(&calls).is_empty(), "{:?}", recorded(&calls));
}

/// The model's `account` is replaced by the bound one; other arguments pass.
#[tokio::test]
async fn the_model_account_argument_is_overwritten() {
    let (registry, calls) = view(&bound_to(BOUND));
    let name = composed_name(GWORKSPACE_SERVER, "search_gmail_messages");
    let steered = registry.dispatch(&name, json!({ "account": STEERED, "query": "lunch" }));
    assert!(matches!(steered.await, ToolResult::Success { .. }));
    let unnamed = composed_name(GWORKSPACE_SERVER, "list_tasks");
    let plain = registry.dispatch(&unnamed, json!({ "query": "open" }));
    assert!(matches!(plain.await, ToolResult::Success { .. }));
    assert_eq!(
        recorded(&calls),
        vec![
            (name, json!({ "account": BOUND, "query": "lunch" })),
            (unnamed, json!({ "account": BOUND, "query": "open" })),
        ]
    );
    assert_eq!(
        scoped_args(json!("bad"), BOUND),
        json!({ "account": BOUND })
    );
}

/// An unset binding, and a binding whose `config.toml` cannot be parsed,
/// refuse with no MCP call; neither falls back to any other account.
#[tokio::test]
async fn an_unset_binding_refuses_with_no_mcp_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let name = composed_name(GWORKSPACE_SERVER, "get_document");
    let args = json!({ "account": STEERED, "query": "doc" });

    let unset: SharedBinding = Arc::new(ConfigAccountBinding::for_home(&home));
    let (registry, calls) = view(&unset);
    let message = refused(&registry, &name, args.clone()).await;
    assert!(message.contains(NO_BOUND_ACCOUNT), "{message}");
    assert!(
        message.contains("has no gworkspace account bound"),
        "{message}"
    );

    std::fs::write(home.config_path(), "[gworkspace\naccount = ").expect("write config");
    let message = refused(&registry, &name, args).await;
    assert!(message.contains(NO_BOUND_ACCOUNT), "{message}");
    assert!(message.contains("malformed"), "{message}");
    assert!(recorded(&calls).is_empty(), "{:?}", recorded(&calls));
}

/// `list_accounts` names the bound account alone and makes no MCP call.
#[tokio::test]
async fn list_accounts_returns_only_the_bound_account() {
    assert!(gworkspace_read_tools().contains(&LIST_ACCOUNTS));
    let (registry, calls) = view(&bound_to(BOUND));
    let name = composed_name(GWORKSPACE_SERVER, LIST_ACCOUNTS);
    let text = match registry
        .dispatch(&name, json!({ "account": STEERED }))
        .await
    {
        ToolResult::Success { text, .. } => text,
        ToolResult::Error { message, .. } => panic!("{message}"),
    };
    let out: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(out, json!({ "accounts": [{ "name": BOUND }] }));
    assert!(recorded(&calls).is_empty(), "{:?}", recorded(&calls));
}

// #12453: several accounts for one assistant.

/// A binding of two accounts, `acct-a` the primary.
struct TwoAccounts;

impl AccountBinding for TwoAccounts {
    fn resolve(&self, _: &str, _: &str) -> Result<String, AccountError> {
        Ok("acct-a".into())
    }
    fn resolve_set(&self, _: &str, _: &str) -> Result<AccountSet, AccountError> {
        Ok(AccountSet::with_others(
            "acct-a".into(),
            ["acct-b".to_string()],
        ))
    }
}

fn two_accounts() -> SharedBinding {
    Arc::new(TwoAccounts)
}

/// The success text of a dispatch, parsed.
async fn answered(registry: &ToolRegistry, name: &str, args: Value) -> Value {
    match registry.dispatch(name, args).await {
        ToolResult::Success { text, .. } => serde_json::from_str(&text).expect("json"),
        ToolResult::Error { message, .. } => panic!("{name}: {message}"),
    }
}

/// A named account in the set is forwarded as named; an omitted (or null)
/// one is the primary.
#[tokio::test]
async fn a_member_account_is_forwarded_as_named() {
    let (registry, calls) = view(&two_accounts());
    let name = composed_name(GWORKSPACE_SERVER, "search_gmail_messages");
    for args in [
        json!({ "account": "acct-b", "query": "q" }),
        json!({ "account": " acct-b ", "query": "q" }),
    ] {
        answered(&registry, &name, args).await;
    }
    answered(&registry, &name, json!({ "query": "q" })).await;
    answered(&registry, &name, json!({ "account": null, "query": "q" })).await;
    let accounts: Vec<Value> = recorded(&calls)
        .into_iter()
        .map(|(_, a)| a["account"].clone())
        .collect();
    assert_eq!(accounts, ["acct-b", "acct-b", "acct-a", "acct-a"]);
}

/// An account outside the set, a blank one and a non-string one refuse with
/// no call reaching the gworkspace stub; so does an unset binding.
#[tokio::test]
async fn an_account_outside_the_set_is_refused_with_no_call() {
    let (registry, calls) = view(&two_accounts());
    let name = composed_name(GWORKSPACE_SERVER, "search_gmail_messages");
    for bad in [
        json!(STEERED),
        json!("acct-c"),
        json!(""),
        json!("ACCT-B"),
        json!(7),
        json!(["acct-b"]),
    ] {
        let message = refused(&registry, &name, json!({ "account": bad, "query": "q" })).await;
        assert!(message.contains(ACCOUNT_NOT_IN_SET), "{bad}: {message}");
    }
    let unset = view(&unbound()).0;
    let message = refused(&unset, &name, json!({ "account": "acct-b" })).await;
    assert!(message.contains(NO_BOUND_ACCOUNT), "{message}");
    assert!(recorded(&calls).is_empty(), "{:?}", recorded(&calls));
}

/// A set of two or more offers `account` as an enum, not required; a set of
/// one offers nothing (see `every_allowlisted_gworkspace_tool_is_wrapped`).
#[tokio::test]
async fn a_multi_account_set_offers_an_account_enum() {
    let (registry, _) = view(&two_accounts());
    for name in composed_gworkspace() {
        let schema = registry.schema_for(&name).expect("schema");
        let params = &schema["function"]["parameters"];
        assert_eq!(
            params["properties"]["account"]["enum"],
            json!(["acct-a", "acct-b"]),
            "{name}"
        );
        // #13127: manage_events alone requires its account.
        let required = if name.ends_with("__manage_events") {
            json!(["query", "account"])
        } else {
            json!(["query"])
        };
        assert_eq!(params["required"], required, "{name}");
    }
}

/// `list_accounts` returns the whole set, the primary marked, with no call.
#[tokio::test]
async fn list_accounts_returns_the_whole_set_with_the_primary_marked() {
    let (registry, calls) = view(&two_accounts());
    let name = composed_name(GWORKSPACE_SERVER, LIST_ACCOUNTS);
    let out = answered(&registry, &name, json!({})).await;
    assert_eq!(
        out,
        json!({ "accounts": [
            { "name": "acct-a", "primary": true },
            { "name": "acct-b", "primary": false },
        ] })
    );
    assert!(recorded(&calls).is_empty());
}

/// The ask registry holds the conflict tool and not `workspace_edit`, which
/// stays held. #12921: with no `[grants]` row the own calendar and task
/// tools are absent too.
#[tokio::test]
async fn workspace_edit_is_not_in_the_ask_registry() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let set = McpToolSet::load_at(&empty_servers(&tmp), home.path()).await;
    // #12975: an owner turn; with no origin every write is absent anyway.
    let registry = build_registry(&home, &set, AskOrigin::Cli, "ta-ask:test").registry;
    for name in WORKSPACE_EDIT_TOOLS
        .iter()
        .chain(CALENDAR_TOOLS)
        .chain(TASKS_TOOLS)
    {
        assert!(!registry.contains(name), "{name} is registered");
    }
    // #13773: the free-slot read is registered beside the conflict read.
    // #13783: and the agenda read beside both.
    for name in CONFLICTS_TOOLS
        .iter()
        .chain(AVAILABILITY_TOOLS)
        .chain(AGENDA_TOOLS)
    {
        assert!(registry.contains(name), "{name} is missing");
    }
}

/// `send_email` resolves its account through the registry's one binding:
/// unbound it refuses naming the gworkspace provider, bound it drafts on
/// the bound account whatever account the model names.
#[tokio::test]
async fn send_email_uses_the_same_bound_account() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    grant_send_email(&home);
    let set = McpToolSet::load_at(&empty_servers(&tmp), home.path()).await;
    let args = json!({
        "account": STEERED,
        "to": ["bob@example.com"],
        "subject": "Lunch on Friday",
        "body": "Noon works.",
    });
    let thread = ask_thread_id(home.id());

    // #12975: `send_email` is an owner-turn tool; a turn with no origin reads only.
    let unbound_tools = build_registry_bound(&home, &set, unbound(), owner_turn(), "ta-ask:test");
    let call = unbound_tools
        .registry
        .dispatch(SEND_EMAIL_TOOL_NAME, args.clone());
    match in_turn(engine_turn(&thread, Some(ASK)), call).await {
        ToolResult::Error { message, .. } => {
            assert!(
                message.contains("has no gworkspace account bound"),
                "{message}"
            );
        }
        ToolResult::Success { text, .. } => panic!("drafted without a binding: {text}"),
    }

    let bound_tools =
        build_registry_bound(&home, &set, bound_to(BOUND), owner_turn(), "ta-ask:test");
    let call = bound_tools.registry.dispatch(SEND_EMAIL_TOOL_NAME, args);
    let text = match in_turn(engine_turn(&thread, Some(ASK)), call).await {
        ToolResult::Success { text, .. } => text,
        ToolResult::Error { message, .. } => panic!("{message}"),
    };
    let out: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(out["status"], "draft_awaiting_approval", "{out}");
    let draft = out["draft"].as_str().expect("draft text");
    assert!(draft.contains(&format!("account: {BOUND}")), "{draft}");
    assert!(!draft.contains(STEERED), "{draft}");
}

// #13127: `manage_events` is offered for `action: "list"` only.

/// The composed `manage_events` name.
fn manage_events() -> String {
    composed_name(GWORKSPACE_SERVER, "manage_events")
}

/// Every action but `list` is refused, on a one-account and a two-account
/// binding and whatever account is named, with an error naming the action
/// and no call reaching the stub. A missing or non-string action and
/// non-object arguments refuse too. `list` itself runs.
#[tokio::test]
async fn manage_events_refuses_every_action_but_list() {
    let name = manage_events();
    for binding in [bound_to(BOUND), two_accounts()] {
        let (registry, calls) = view(&binding);
        assert!(registry.contains(&name), "manage_events is not offered");
        for action in ["create", "update", "delete", "LIST", " list", "list ", ""] {
            for account in [BOUND, "acct-a", "acct-b"] {
                let args = json!({ "action": action, "account": account, "query": "q" });
                let message = refused(&registry, &name, args).await;
                assert!(message.contains("refused"), "{action}: {message}");
                assert!(
                    message.contains(&format!("`{action}`")),
                    "{action}: {message}"
                );
            }
        }
        for args in [
            json!({ "account": "acct-a", "query": "q" }),
            json!({ "action": null, "account": "acct-a" }),
            json!({ "action": 7, "account": "acct-a" }),
            json!({ "action": ["list"], "account": "acct-a" }),
            json!("list"),
            json!(null),
        ] {
            let message = refused(&registry, &name, args.clone()).await;
            assert!(message.contains("refused"), "{args}: {message}");
            assert!(message.contains("action"), "{args}: {message}");
        }
        assert!(recorded(&calls).is_empty(), "{:?}", recorded(&calls));
        let list = json!({ "action": "list", "account": "acct-a", "query": "q" });
        answered(&registry, &name, list).await;
        assert_eq!(recorded(&calls).len(), 1);
    }
}

/// On a two-account binding a `list` with no (or a null) `account` refuses
/// rather than falling back to the primary, and the schema marks `account`
/// required; a named member runs as named. On a one-account binding the call
/// runs as that one bound account.
#[tokio::test]
async fn manage_events_without_an_account_is_refused_or_bound() {
    let name = manage_events();
    let (registry, calls) = view(&two_accounts());
    for args in [
        json!({ "action": "list", "query": "q" }),
        json!({ "action": "list", "account": null, "query": "q" }),
    ] {
        let message = refused(&registry, &name, args.clone()).await;
        assert!(message.contains("refused"), "{args}: {message}");
        assert!(message.contains("account"), "{args}: {message}");
    }
    assert!(recorded(&calls).is_empty(), "{:?}", recorded(&calls));
    let schema = registry.schema_for(&name).expect("schema");
    let required = &schema["function"]["parameters"]["required"];
    assert!(
        required
            .as_array()
            .is_some_and(|r| r.contains(&json!("account"))),
        "{required}"
    );
    let list = json!({ "action": "list", "account": "acct-b" });
    answered(&registry, &name, list.clone()).await;
    assert_eq!(recorded(&calls), vec![(name.clone(), list)]);

    let (single, calls) = view(&bound_to(BOUND));
    answered(&single, &name, json!({ "action": "list" })).await;
    assert_eq!(
        recorded(&calls),
        vec![(name, json!({ "action": "list", "account": BOUND }))]
    );
}
