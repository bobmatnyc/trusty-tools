//! Running an approved write action from `ta approve` (#13321).
//!
//! Why: the owner approves at his terminal, in a process that holds no ask
//! engine, so the run rebuilds the instance's own tools there.
//! What: [`ActionRunner`] is the seam [`super::store::approve_action_step`]
//! calls. [`LiveRunner`] builds the instance's production engine, loads its
//! MCP set as an ask does, builds the registry for the action's file session
//! with no approval wrapper ([`crate::ask::tools::build_registry_direct`]),
//! and dispatches the stored tool with the stored arguments inside an engine
//! turn of the action's thread from the `cli` origin, since the approval came
//! from the owner at this Mac. A tool the registry no longer holds (its
//! `[grants]` row was removed) answers the registry's unknown-tool error.
//! Test: the seam, `crate::ask::tests::approved_write_tests::approve_runs_the_stored_arguments_once_after_presence`;
//! the live run is a macOS manual check (Touch ID, #13321).

use std::sync::Arc;

use async_trait::async_trait;
use trusty_code::tools::ToolResult;

use trusty_code::mcp::register_configured_tools;

use super::store::StoredAction;
use crate::ask::AskEngine;
use crate::ask::about_me::AboutTurn;
use crate::ask::archive_eligibility::facts_records::{
    GworkspaceReader, MailReader, recheck_approved,
};
use crate::ask::archive_eligibility::is_archive_or_label;
use crate::ask::bound_account::forced_account;
use crate::ask::gw_backend::GWORKSPACE_PROVIDER;
use crate::ask::owner_turns::{AskOrigin, AskTurn, in_turn};
use crate::ask::tools::build_registry_direct;
use crate::assistants::AssistantHome;
use crate::channels::accounts::ConfigAccountBinding;

/// Runs one approved action and answers the tool's result.
#[async_trait]
pub trait ActionRunner: Send + Sync {
    /// Run `action`'s stored tool with its stored arguments for `home`.
    async fn run(&self, home: &AssistantHome, action: &StoredAction) -> ToolResult;

    /// The Google account `home`'s writes run as now, or why there is none.
    ///
    /// Why: #13317 — `ta approve` runs a Google write only under the binding
    /// it was proposed under; this is the binding the run would use.
    /// What: [`forced_account`] over the home's own `[gworkspace]` binding,
    /// the one the run's tools resolve.
    /// Test: `crate::ask::tests::google_writes_tests::an_approve_after_a_rebind_is_refused_and_runs_nothing`.
    fn bound_account(&self, home: &AssistantHome) -> Result<String, String> {
        let binding = ConfigAccountBinding::for_home(home);
        forced_account(&binding, home.id().as_str(), GWORKSPACE_PROVIDER).map_err(|e| e.to_string())
    }

    /// A reader of `home`'s mail for the recheck before an approved archive
    /// or label run (#13772); the default has none, so such a run is refused.
    async fn mail_reader(&self, _home: &AssistantHome) -> Option<Arc<dyn MailReader>> {
        None
    }
}

/// [`recheck_approved`] for `action` with `runner`'s account and reader;
/// `Err` is the review text, and the action does not run.
/// Test: `crate::ask::tests::provider_facts_tests::a_message_changed_after_approval_does_not_run`.
pub(super) async fn recheck(
    home: &AssistantHome,
    action: &StoredAction,
    runner: &dyn ActionRunner,
) -> Result<(), String> {
    if !is_archive_or_label(&action.tool, &action.args) {
        return Ok(());
    }
    let reader = runner.mail_reader(home).await;
    let account = runner.bound_account(home);
    let check = action.facts_check.as_ref();
    recheck_approved(
        &action.tool,
        &action.args,
        check,
        account,
        reader.as_deref(),
    )
    .await
}

/// The production runner: the instance's own tools, built in this process.
#[derive(Debug, Clone, Copy, Default)]
pub struct LiveRunner;

#[async_trait]
impl ActionRunner for LiveRunner {
    async fn run(&self, home: &AssistantHome, action: &StoredAction) -> ToolResult {
        match AskEngine::production(home.clone()) {
            Ok(engine) => engine.run_approved(action).await,
            Err(e) => ToolResult::err(format!("the assistant's tools could not be built: {e}")),
        }
    }

    /// The loaded gworkspace read tool of a fresh production engine; `None`
    /// when the engine or its MCP set cannot be built.
    // #13772 fix round: loaded for archive and label runs only.
    async fn mail_reader(&self, home: &AssistantHome) -> Option<Arc<dyn MailReader>> {
        let engine = AskEngine::production(home.clone()).ok()?;
        let root = engine.project_root().ok()?;
        let mcp = engine.mcp_tools(&root).await.ok()?;
        let mut loaded = trusty_code::tools::ToolRegistry::new();
        register_configured_tools(&mut loaded, &mcp);
        Some(Arc::new(GworkspaceReader::from_loaded(&loaded)))
    }
}

impl AskEngine {
    /// Dispatch `action` through this engine's unwrapped registry.
    async fn run_approved(&self, action: &StoredAction) -> ToolResult {
        let root = match self.project_root() {
            Ok(root) => root,
            Err(e) => return ToolResult::err(e.to_string()),
        };
        let mcp = match self.mcp_tools(&root).await {
            Ok(mcp) => mcp,
            Err(e) => return ToolResult::err(e.to_string()),
        };
        let turn = AboutTurn {
            origin: Some(AskOrigin::Cli),
            ..AboutTurn::default()
        };
        let binding = Arc::new(ConfigAccountBinding::for_home(&self.home));
        let tools = build_registry_direct(&self.home, &mcp, binding, turn, &action.session);
        // #13321: the owner approved at this Mac, so the run is a `cli` turn.
        // #12975: marked, so nothing it dispatches can record a proposal.
        let ask_turn = AskTurn::engine(action.thread_id.clone(), None)
            .with_origin(Some(AskOrigin::Cli))
            .for_approved_run();
        in_turn(
            ask_turn,
            tools.registry.dispatch(&action.tool, action.args.clone()),
        )
        .await
    }
}
