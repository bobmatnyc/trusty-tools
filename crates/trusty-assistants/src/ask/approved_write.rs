//! The approved-write wrapper: one gate in front of every outside write tool
//! of the ask path (#13321).
//!
//! Why: #13321 — a write that leaves the assistant's own stores
//! runs free, after the owner's Touch ID approval, or not at all, and which
//! of the three applies is the owner's runtime choice per tool, never a
//! rebuild. Each write tool used to carry its own rule (`[grants]` rows,
//! typed yes); new Google, Slack and Notion writes (#13317, #12798,
//! #13318) register behind this one wrapper instead.
//! What: [`wrap`] replaces each [`is_gated_write`] tool of a finished
//! registry with an [`ApprovedWriteTool`] of the same name and schema. On
//! every call the wrapper reads the tool's class from `[write_classes]` in
//! the instance's `config.toml` ([`classes`]): `free` runs the inner tool,
//! `refused` runs nothing, and `approve` (the default for every write tool
//! the table does not name) records the exact arguments as a pending action
//! ([`store::propose_blocking`]) and runs nothing. `ta approve <instance>
//! <id> --yes` ([`store::approve_action_step`]) then asks for presence with
//! audience [`store::ACTION_AUDIENCE`] through the existing
//! [`crate::handoff::approval_gate::PresenceGate`] and runs the stored
//! arguments once ([`runner`]). Only an engine turn on an owner channel may
//! propose, as with [`crate::ask::approval`].
//! Not wrapped: tools with their own owner gate (`send_email`,
//! `propose_handoff`, the private invite copy) and the writes into the
//! assistant's own stores ([`OWN_STORE_WRITES`]).
//! #13317: a Google write ([`google`]) is classed per call from its
//! arguments, with default rows for the keys the table does not name, and
//! runs or is proposed only as the instance's own bound account.
//! #13369: `ta decline` and the owner's chat reply decline a pending action
//! ([`decline`]); it never runs.
//! Test: `crate::ask::tests::approved_write_tests` — the whole module;
//! `crate::ask::tests::approved_write_decline_tests` for the decline.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use crate::ask::about_me::is_write_class;
use crate::ask::archive_eligibility::{FactsCheck, SharedFacts, no_code_facts, screen_call};
use crate::ask::gw_scope::SharedBinding;
use crate::ask::memory_write::{MEMORY_FORGET_TOOL_NAME, MEMORY_REMEMBER_TOOL_NAME};
use crate::ask::owner_turns::AskTurn;
use crate::ask::save_markdown::SAVE_MARKDOWN_TOOL_NAME;
use crate::assistants::AssistantHome;
use crate::handoff::architect::ask_thread_id;

// #13321: loaded through `#[path]` from `tools.rs`, so each child names its file.
#[path = "approved_write/classes.rs"]
pub mod classes;
// #13369: declining a pending action by its `pa-` id.
#[path = "approved_write/decline.rs"]
pub mod decline;
// #13317: the Google writes' per-call keys, defaults and account check.
#[path = "approved_write/google.rs"]
pub mod google;
// The title of an event or task that a proposed write names only by its id.
#[path = "approved_write/named_item.rs"]
pub mod named_item;
#[path = "approved_write/runner.rs"]
pub mod runner;
#[path = "approved_write/store.rs"]
pub mod store;

pub use classes::{WRITE_CLASSES_TABLE, WriteClass, WriteClasses, class_now, class_now_for};
pub use named_item::ItemReader;
pub use runner::{ActionRunner, LiveRunner};
pub use store::{
    ACTION_AUDIENCE, ActionError, ActionOutcome, ActionStep, PENDING_ACTIONS_FILE, StoredAction,
    approve_action_step,
};

/// Write tools that change only the assistant's own stores (its thread file
/// store and its own palace); each keeps its own rule and is not wrapped.
pub const OWN_STORE_WRITES: &[&str] = &[
    SAVE_MARKDOWN_TOOL_NAME,
    MEMORY_REMEMBER_TOOL_NAME,
    MEMORY_FORGET_TOOL_NAME,
];

/// Whether [`wrap`] puts `name` behind the class table.
///
/// What: a tool the class table in [`crate::ask::about_me`] names `write`, minus
/// [`OWN_STORE_WRITES`]. The self-gated tools (`send_email`,
/// `propose_handoff`, the invite copy) carry other classes there, so they
/// are never wrapped, and a new write tool added to that table is wrapped
/// with no change here.
/// Test: `crate::ask::tests::approved_write_tests::only_outside_writes_are_wrapped_and_send_email_keeps_its_gate`.
pub fn is_gated_write(name: &str) -> bool {
    is_write_class(name) && !OWN_STORE_WRITES.contains(&name)
}

/// `registry` with every [`is_gated_write`] tool behind an
/// [`ApprovedWriteTool`] for `home`, saving into file session `session`.
///
/// What: the other tools are kept as they are; each wrapped tool keeps its
/// name and schema and dispatches into a registry holding only the inner
/// write tools. A registry with no such tool is returned unchanged. #13317:
/// a Google write checks `binding` (the registry's one account binding)
/// before it runs or proposes anything.
/// Test: `crate::ask::tests::approved_write_tests::only_outside_writes_are_wrapped_and_send_email_keeps_its_gate`,
/// `crate::ask::tests::google_writes_tests::an_unbound_instance_records_and_runs_nothing`.
pub fn wrap(
    registry: ToolRegistry,
    home: &AssistantHome,
    session: &str,
    binding: SharedBinding,
) -> ToolRegistry {
    // #13772: with no loaded reader, archive and label stay Review; the ask
    // path calls `wrap_with_facts` with the provider source instead.
    wrap_with_facts(registry, home, session, binding, no_code_facts())
}

/// [`wrap`] with `facts`, the code-built message facts an archive or label
/// call is screened against (#13772).
/// Test: `crate::ask::tests::archive_proposal_gate_tests::an_eligible_promo_archive_is_proposed_for_approval`.
pub fn wrap_with_facts(
    registry: ToolRegistry,
    home: &AssistantHome,
    session: &str,
    binding: SharedBinding,
    facts: SharedFacts,
) -> ToolRegistry {
    wrap_with_items(registry, home, session, binding, facts, None)
}

/// [`wrap_with_facts`] with `items`, the reader of the event or task that a
/// proposed write names only by its id; without one, no title is recorded.
/// Test: `crate::ask::tests::approval_item_tests::a_deletion_shows_what_was_read`.
pub fn wrap_with_items(
    registry: ToolRegistry,
    home: &AssistantHome,
    session: &str,
    binding: SharedBinding,
    facts: SharedFacts,
    items: Option<Arc<ItemReader>>,
) -> ToolRegistry {
    let names: Vec<String> = registry
        .schemas()
        .iter()
        .filter_map(|s| s["function"]["name"].as_str().map(str::to_string))
        .collect();
    let (gated, plain): (Vec<String>, Vec<String>) =
        names.into_iter().partition(|n| is_gated_write(n));
    if gated.is_empty() {
        return registry;
    }
    let inner = Arc::new(registry.gated(&gated));
    let mut out = registry.gated(&plain);
    for name in gated {
        if let Some(schema) = inner.schema_for(&name) {
            out.register(Arc::new(ApprovedWriteTool {
                name,
                schema,
                inner: Arc::clone(&inner),
                home: home.clone(),
                session: session.to_string(),
                binding: Arc::clone(&binding),
                facts: Arc::clone(&facts),
                items: items.clone(),
            }));
        }
    }
    out
}

/// One write tool behind the class table. Test: see [`wrap`].
pub struct ApprovedWriteTool {
    name: String,
    schema: Value,
    inner: Arc<ToolRegistry>,
    home: AssistantHome,
    session: String,
    binding: SharedBinding,
    /// #13772: the code-built message facts archive and label calls use.
    facts: SharedFacts,
    /// Reads the title a proposal records; see [`wrap_with_items`].
    items: Option<Arc<ItemReader>>,
}

#[async_trait]
impl ToolExecutor for ApprovedWriteTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn schema(&self) -> Value {
        self.schema.clone()
    }

    /// Why: the one place a wrapped write decides free, approve or refused.
    /// What: #13317: a Google write is first held to the instance's bound
    /// account ([`google::bound_account`]); a refusal runs and records
    /// nothing. Then reads the class of this call now ([`class_now_for`]);
    /// `free` dispatches the inner tool; `refused` answers an error and runs
    /// nothing; `approve` refuses a turn the engine did not make or one off
    /// the owner channel, then records the exact `args` (and, for a Google
    /// write, the bound account) on a blocking task and answers the pending
    /// id and the `ta approve` line. Nothing runs on the approve path.
    /// #13772: before `free` or `approve`, an archive or label call passes
    /// [`screen_call`]; a failing call runs and records nothing. #13772 fix
    /// round: a proposal records what it was checked against ([`FactsCheck`])
    /// for the recheck before an approved run.
    /// Test: `crate::ask::tests::approved_write_tests::a_write_call_records_the_exact_arguments_and_runs_nothing`,
    /// `crate::ask::tests::approved_write_tests::a_config_change_flips_a_write_between_free_and_approve`,
    /// `crate::ask::tests::approved_write_tests::a_refused_class_runs_nothing_and_records_nothing`,
    /// `crate::ask::tests::approved_write_tests::a_call_off_the_owner_channel_records_nothing`,
    /// `crate::ask::tests::google_writes_tests::each_class_path_runs_proposes_or_refuses`,
    /// `crate::ask::tests::google_writes_tests::a_binding_of_another_instance_is_refused_before_dispatch`,
    /// `crate::ask::tests::archive_proposal_gate_tests::an_archive_proposal_for_an_important_fyi_is_not_presented_as_archive`.
    async fn execute(&self, args: Value) -> ToolResult {
        let account = if google::is_google_write(&self.name) {
            let assistant = self.home.id().as_str();
            match google::bound_account(&*self.binding, assistant, &self.name, &args) {
                Ok(account) => Some(account),
                Err(refusal) => return ToolResult::err(refusal),
            }
        } else {
            None
        };
        let class = class_now_for(&self.home, &self.name, &args);
        if self.name == super::gmail_archive::NAME
            && (class != WriteClass::Approve || !super::gmail_archive::valid(&args))
        {
            return ToolResult::err(
                "Archive requires approval and 1 to 25 distinct Gmail message IDs only.",
            );
        }
        // #13772: an archive or label call failing the eligibility rule is
        // neither run nor proposed; it answers keep or review with reasons.
        let mut check = None;
        if class != WriteClass::Refused {
            match screen_call(&self.name, &args, &*self.facts).await {
                Ok(c) => check = c,
                Err(refusal) => return ToolResult::err(refusal),
            }
        }
        match class {
            WriteClass::Free => self.inner.dispatch(&self.name, args).await,
            WriteClass::Refused => ToolResult::err(format!(
                "`{}` is refused for this assistant by `[{WRITE_CLASSES_TABLE}]` in its \
                 config.toml; nothing was run",
                self.name
            )),
            WriteClass::Approve => self.propose(args, account, check).await,
        }
    }
}

impl ApprovedWriteTool {
    /// The approve path of [`ToolExecutor::execute`]; `account` is the bound
    /// account of a Google write, recorded for `ta approve` (#13317).
    async fn propose(
        &self,
        args: Value,
        account: Option<String>,
        facts_check: Option<FactsCheck>,
    ) -> ToolResult {
        // The turn is task-local: read it here, before `spawn_blocking`.
        let turn = AskTurn::current_or(ask_thread_id(self.home.id()));
        if !turn.from_engine() {
            return ToolResult::err("this call is not part of an ask turn; nothing was proposed");
        }
        // #13321: the origin check of `super::approval`, unchanged.
        if !turn.owner_channel() {
            return ToolResult::err(
                "this ask did not come from the owner's channel; nothing was proposed",
            );
        }
        // Read by code as the bound account, never taken from the call's text.
        let facts_check = match (&self.items, facts_check) {
            (Some(items), None) => items.read(&self.name, &args, account.as_deref()).await,
            (_, check) => check,
        };
        let home = self.home.clone();
        let request = store::ProposeRequest {
            tool: self.name.clone(),
            args,
            thread_id: turn.thread_id().to_string(),
            session: self.session.clone(),
            account,
            facts_check,
        };
        let proposed =
            tokio::task::spawn_blocking(move || store::propose_blocking(&home, request)).await;
        let action = match proposed {
            Ok(Ok(action)) => action,
            Ok(Err(e)) => return ToolResult::err(e.to_string()),
            Err(e) => return ToolResult::err(format!("the proposal did not finish: {e}")),
        };
        let approve = format!(
            "{} approve {} {} --yes",
            env!("TA_BIN_NAME"),
            self.home.id(),
            action.id
        );
        // #13772: the senders and subjects come from the recorded check, read
        // by code from each message; the model's own text names none of them.
        if self.name == super::gmail_archive::NAME {
            return ToolResult::ok(json!({
                "status":"pending_approval", "id": action.id, "tool": self.name,
                "approve": approve, "messages": super::gmail_archive::proposal_messages(&action),
                "note":"Manual review required. Nothing archived. Show the owner each message's sender and subject exactly as listed in `messages`; the Touch ID prompt and the review list the same. Do not claim the messages are safe to archive. Approval applies only to this exact selection."
            }).to_string());
        }
        let mut answer = json!({
            "status": "pending_approval",
            "id": action.id,
            "tool": self.name,
            "approve": approve,
            "note": "Nothing was run. The owner approves this exact call with Touch ID by \
                     running the `approve` line; changed arguments need a new proposal.",
        });
        if let Some(item) = named_item::proposal_item(&self.home, &action) {
            answer["item"] = item;
            answer["show"] = json!(
                "Name the event or task to the owner by the title in `item`, exactly as given. \
                 If `item` has `applies_to`, say it directly after the action."
            );
        }
        ToolResult::ok(answer.to_string())
    }
}
