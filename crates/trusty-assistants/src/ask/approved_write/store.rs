//! Pending write actions and the `ta approve` step that runs them (#13321).
//!
//! Why: an approve-class write must run exactly the call the owner saw, at
//! most once, and only after his presence check; a changed argument must
//! never run under an approval given for other arguments.
//! What: `<home>/stores/pending_actions.jsonl`, append-only and exclusively
//! locked (the [`LockedJsonl`] format of the handoff ledgers). Three lines
//! per action: `proposed` (tool, exact arguments, their canonical SHA-256,
//! instance, thread and file session), `approved` (the sealed
//! [`ApprovalProof`], written before the run) and `decided` (the outcome).
//! An action with `approved` and no `decided` has an unknown outcome and is
//! never run again. #13369: a declined action is a `decided` line marked
//! [`Declined`] ([`super::decline`]); it never runs. The presence check is
//! the existing [`PresenceGate`] with audience [`ACTION_AUDIENCE`]; the proof binds the
//! tool as `kind` and the tool plus the argument hash as `text`, with the hash
//! of the title it showed for an item named by its id ([`super::named_item`]).
//! Test: `crate::ask::tests::approved_write_tests` — the store and step tests.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use super::classes::{WriteClass, class_now_for};
use super::google::is_google_write;
use super::is_gated_write;
use super::named_item::{self, sealed_text};
use super::runner::{ActionRunner, recheck};
use crate::ask::approval::payload_hash;
use crate::ask::archive_eligibility::FactsCheck;
use crate::ask::bound_account::run_as_approved;
use crate::ask::owner_turns::AskTurn;
use crate::ask::tools::gmail_archive;
use crate::assistants::AssistantHome;
use crate::handoff::approval_gate::{GateError, PresenceGate, shown};
use crate::handoff::approvals::Approvals;
use crate::handoff::architect;
use crate::handoff::decline::{DeclineVia, Declined};
use crate::handoff::ledger::{JsonlRecord, LockedJsonl, now};
use crate::handoff::proof::{ApprovalProof, Binding};

/// File name of the pending-action store inside the home's `stores/` dir.
pub const PENDING_ACTIONS_FILE: &str = "pending_actions.jsonl";

/// Record format version written by this build.
pub const PENDING_ACTION_RECORD_VERSION: u32 = 1;

/// The second proof audience under the one tier rule (see #13321).
pub const ACTION_AUDIENCE: &str = "assistant-action";

/// The prefix of every pending-action id: `pa-<10 hex>`.
pub const ACTION_ID_PREFIX: &str = "pa-";

/// The most result characters a `decided` line keeps.
const MAX_RESULT_CHARS: usize = 2_000;

/// One store line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rec", rename_all = "snake_case")]
pub(crate) enum ActionRecord {
    /// Written by the wrapped tool. Nothing runs.
    Proposed {
        v: u32,
        id: String,
        at: String,
        tool: String,
        args: Value,
        args_sha256: String,
        instance: String,
        thread_id: String,
        session: String,
        /// #13317: the bound account id (never a token) of a Google write.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
        /// #13772: what an archive or label call was checked against.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        facts_check: Option<FactsCheck>,
    },
    /// Written by `ta approve --yes` after Granted, before the run.
    Approved {
        v: u32,
        id: String,
        at: String,
        proof: ApprovalProof,
    },
    /// Written after the run returned, or by a decline (#13369).
    Decided {
        v: u32,
        id: String,
        at: String,
        outcome: ActionOutcome,
        /// #13369: set on a decline, whose `outcome` is a failure that ran
        /// nothing; an older binary ignores the field and refuses to approve.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        declined: Option<Declined>,
    },
}

impl JsonlRecord for ActionRecord {
    const VERSION: u32 = PENDING_ACTION_RECORD_VERSION;
    fn version(&self) -> u32 {
        match self {
            Self::Proposed { v, .. } | Self::Approved { v, .. } | Self::Decided { v, .. } => *v,
        }
    }
}

/// What an approved action's run produced. Final either way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ActionOutcome {
    /// The tool answered success; `result` is its text, cut.
    Ran { result: String },
    /// The tool answered an error.
    Failed { error: String },
}

/// Where one action stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionState {
    /// Proposed; nothing ran.
    Pending,
    /// Approved and started; the outcome was never recorded.
    OutcomeUnknown,
    /// Ran once.
    Decided(ActionOutcome),
    /// #13369: declined by the owner; nothing ran and approving it is refused.
    Declined { at: String, via: DeclineVia },
}

/// One proposed action folded with its later lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredAction {
    pub id: String,
    pub tool: String,
    /// The exact arguments of the proposed call.
    pub args: Value,
    /// Lower-case hex SHA-256 of `args`' canonical JSON, recorded at proposal.
    pub args_sha256: String,
    pub instance: String,
    pub thread_id: String,
    /// The file session the registry was built for.
    pub session: String,
    /// #13317: the account a Google write was proposed under; `None` for
    /// any other write.
    pub account: Option<String>,
    /// #13772: the archive or label check recorded with the proposal, or the
    /// item a calendar or task write names only by its id.
    pub facts_check: Option<FactsCheck>,
    pub state: ActionState,
}

/// What a wrapped tool asks [`propose_blocking`] to record.
#[derive(Debug, Clone)]
pub struct ProposeRequest {
    pub tool: String,
    pub args: Value,
    pub thread_id: String,
    pub session: String,
    /// #13317: the bound account of a Google write; `None` otherwise.
    pub account: Option<String>,
    /// #13772: the archive or label check, or the item read by its id; `None`
    /// for any other write.
    pub facts_check: Option<FactsCheck>,
}

/// Why nothing was proposed, approved or run.
#[derive(Debug, Error)]
pub enum ActionError {
    /// The store could not be opened, read or written.
    #[error("the pending-action store could not be used: {0}")]
    Store(String),
    /// The instance is stopped.
    #[error("{0}; nothing was approved")]
    Stopped(String),
    /// The id names a pending action and a handoff proposal both.
    #[error("`{id}` names both a write action and a handoff; nothing was approved")]
    Ambiguous { id: String },
    /// The action belongs to another instance.
    #[error("write action `{id}` belongs to another instance; nothing was approved")]
    InstanceMismatch { id: String },
    /// The stored arguments no longer match their recorded hash.
    #[error("write action `{id}`: the arguments changed since they were proposed; nothing was run")]
    ArgsChanged { id: String },
    /// The stored tool is not a wrapped write; a tampered line could name a
    /// tool with its own gate (`send_email`) and skip that gate.
    #[error("write action `{id}`: `{tool}` is not an approved-write tool; nothing was run")]
    NotAGatedWrite { id: String, tool: String },
    /// `ta approve` was called from inside an ask turn; only the owner's
    /// terminal approves.
    #[error("write action `{id}` cannot be approved from inside an ask turn; nothing was approved")]
    InTurn { id: String },
    /// #13317: the instance's Google account binding is not the one the
    /// action was proposed under, or cannot be read now.
    #[error(
        "write action `{id}`: the Google account binding changed since it was proposed; \
         nothing was run"
    )]
    BindingChanged { id: String },
    /// #13317: a Google write whose proposal recorded no account (a line
    /// from before #13317) cannot be held to one, so it never runs.
    #[error(
        "write action `{id}`: its proposal recorded no Google account, so it cannot be held \
         to one; nothing was run; ask again to propose it under the bound account"
    )]
    NoRecordedAccount { id: String },
    /// The tool's class is now `refused`.
    #[error("write action `{id}`: `{tool}` is now refused by `[write_classes]`; nothing was run")]
    ClassRefused { id: String, tool: String },
    /// The action already ran, or started and its outcome is unknown.
    #[error("write action `{id}` was already approved: {outcome}")]
    AlreadyApproved { id: String, outcome: String },
    /// The presence gate sealed no proof.
    #[error("write action `{id}` was not approved: {source}")]
    NotApproved {
        id: String,
        #[source]
        source: GateError,
    },
    /// The run answered an error; it is recorded and not retried.
    #[error("write action `{id}` ran and `{tool}` answered an error: {error}")]
    ToolFailed {
        id: String,
        tool: String,
        error: String,
    },
    /// The run returned but its outcome could not be recorded; approving
    /// again refuses as outcome unknown.
    #[error("write action `{id}` ran, but its outcome could not be recorded: {reason}")]
    OutcomeNotRecorded { id: String, reason: String },
    /// #13369: the owner declined the action; it never runs.
    #[error("write action `{id}` was declined by the owner; nothing was run")]
    Declined { id: String },
    /// #13369: the decline could not be read or written; still pending.
    #[error(
        "write action `{id}` was not declined: {reason}; it is still pending and nothing was run"
    )]
    DeclineNotRecorded { id: String, reason: String },
}

/// What `ta approve` produced for an id.
#[derive(Debug)]
pub enum ActionStep {
    /// The id is not a pending action of this instance; try the handoffs.
    NotAnAction,
    /// No `--yes`: the action, rendered. Nothing ran.
    Review(String),
    /// `--yes`: the action ran once; the tool's text.
    Ran {
        id: String,
        tool: String,
        result: String,
    },
}

/// The store path under `home`. Touches no filesystem.
pub fn store_path(home: &AssistantHome) -> PathBuf {
    home.stores_dir().join(PENDING_ACTIONS_FILE)
}

fn store_err(e: impl std::fmt::Display) -> ActionError {
    ActionError::Store(e.to_string())
}

/// Fold every line into per-id actions. The first `proposed` line of an id
/// wins; a later line for an unknown id is ignored.
pub(crate) fn fold(records: &[ActionRecord]) -> HashMap<String, StoredAction> {
    let mut out: HashMap<String, StoredAction> = HashMap::new();
    for record in records {
        match record {
            ActionRecord::Proposed {
                id,
                tool,
                args,
                args_sha256,
                instance,
                thread_id,
                session,
                account,
                facts_check,
                ..
            } => {
                out.entry(id.clone()).or_insert_with(|| StoredAction {
                    id: id.clone(),
                    tool: tool.clone(),
                    args: args.clone(),
                    args_sha256: args_sha256.clone(),
                    instance: instance.clone(),
                    thread_id: thread_id.clone(),
                    session: session.clone(),
                    account: account.clone(),
                    facts_check: facts_check.clone(),
                    state: ActionState::Pending,
                });
            }
            ActionRecord::Approved { id, .. } => {
                if let Some(action) = out.get_mut(id)
                    && action.state == ActionState::Pending
                {
                    action.state = ActionState::OutcomeUnknown;
                }
            }
            // #13369: a decline counts only on a pending action; the first wins.
            ActionRecord::Decided {
                id,
                at,
                declined: Some(Declined { via }),
                ..
            } => {
                if let Some(action) = out.get_mut(id)
                    && action.state == ActionState::Pending
                {
                    action.state = ActionState::Declined {
                        at: at.clone(),
                        via: *via,
                    };
                }
            }
            ActionRecord::Decided { id, outcome, .. } => {
                if let Some(action) = out.get_mut(id) {
                    action.state = ActionState::Decided(outcome.clone());
                }
            }
        }
    }
    out
}

/// Record a pending action. Never runs it.
///
/// What: under the store lock, a pending action with the same instance,
/// thread, tool and argument hash is returned as is (a retried call keeps
/// its id and the item read first); otherwise mints `pa-<10 hex>` and appends
/// one `proposed` line holding the exact `args`. Blocks on the lock.
/// Test: `crate::ask::tests::approved_write_tests::a_write_call_records_the_exact_arguments_and_runs_nothing`,
/// `crate::ask::tests::approval_item_tests::a_repeated_proposal_keeps_the_item_read_first`.
pub fn propose_blocking(
    home: &AssistantHome,
    request: ProposeRequest,
) -> Result<StoredAction, ActionError> {
    let instance = home.id().to_string();
    let args_sha256 = payload_hash(&request.args);
    let mut log =
        LockedJsonl::<ActionRecord>::open_blocking(&store_path(home)).map_err(store_err)?;
    let actions = fold(log.records());
    if let Some(open) = actions.values().find(|a| {
        a.state == ActionState::Pending
            && a.instance == instance
            && a.thread_id == request.thread_id
            && a.tool == request.tool
            && a.args_sha256 == args_sha256
            && a.account == request.account
    }) {
        return Ok(open.clone());
    }
    let id = format!(
        "{ACTION_ID_PREFIX}{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    );
    if actions.contains_key(&id) {
        return Err(store_err(format!(
            "id `{id}` already exists; propose again"
        )));
    }
    log.append(ActionRecord::Proposed {
        v: PENDING_ACTION_RECORD_VERSION,
        id: id.clone(),
        at: now(),
        tool: request.tool.clone(),
        args: request.args.clone(),
        args_sha256: args_sha256.clone(),
        instance: instance.clone(),
        thread_id: request.thread_id.clone(),
        session: request.session.clone(),
        account: request.account.clone(),
        facts_check: request.facts_check.clone(),
    })
    .map_err(store_err)?;
    Ok(StoredAction {
        id,
        tool: request.tool,
        args: request.args,
        args_sha256,
        instance,
        thread_id: request.thread_id,
        session: request.session,
        account: request.account,
        facts_check: request.facts_check,
        state: ActionState::Pending,
    })
}

/// The one line shown on stderr and in the presence dialog: the action and
/// the facts of its stored arguments, or [`GateError::Facts`].
/// Test: `crate::ask::tests::gmail_archive_tests::the_proposal_and_touch_id_text_show_each_sender_and_subject`,
/// `crate::ask::tests::approved_write_tests::approve_runs_the_stored_arguments_once_after_presence`.
fn request_line(action: &StoredAction) -> Result<String, GateError> {
    // #13772: an archive names each message by its code-read sender and subject.
    if action.tool == gmail_archive::NAME {
        return Ok(gmail_archive::request_line(action));
    }
    named_item::request_line(action).map_err(GateError::Facts)
}

/// The review `ta approve` prints without `--yes`, escaped for a terminal.
fn review(home: &AssistantHome, action: &StoredAction) -> String {
    let status = match &action.state {
        ActionState::Pending => "pending".to_string(),
        ActionState::OutcomeUnknown => "approved, outcome unknown".to_string(),
        ActionState::Decided(ActionOutcome::Ran { .. }) => "ran".to_string(),
        ActionState::Decided(ActionOutcome::Failed { error }) => format!("failed: {error}"),
        ActionState::Declined { at, .. } => format!("declined at {at}"),
    };
    let args = serde_json::to_string_pretty(&action.args).unwrap_or_else(|_| "?".into());
    let args: Vec<String> = args.split('\n').map(shown).collect();
    format!(
        "id: {id}\ntool: {tool}\nclass now: {class}\nstatus: {status}\narguments:\n{args}\n\
         {messages}\nNothing was run. To run it, re-run with --yes: {bin} approve {instance} {id} --yes\n",
        id = shown(&action.id),
        tool = shown(&action.tool),
        class = class_now_for(home, &action.tool, &action.args).as_str(),
        status = shown(&status),
        args = args.join("\n"),
        messages = named_item::review_lines(action),
        bin = env!("TA_BIN_NAME"),
        instance = home.id(),
    )
}

/// Whether `path` exists; a metadata error is a store error, never "absent".
fn exists(path: &Path) -> Result<bool, ActionError> {
    path.try_exists().map_err(store_err)
}

/// The checks every approve runs under the store lock, before the prompt
/// and again after it. #13369: a declined action is refused at both.
fn check(home: &AssistantHome, action: &StoredAction) -> Result<(), ActionError> {
    let id = action.id.clone();
    if let ActionState::Declined { .. } = action.state {
        return Err(ActionError::Declined { id });
    }
    settled(action)?;
    if action.instance != home.id().as_str() {
        return Err(ActionError::InstanceMismatch { id });
    }
    // #13321: the direct registry would skip a self-gated tool's own gate.
    if !is_gated_write(&action.tool) {
        return Err(ActionError::NotAGatedWrite {
            id,
            tool: action.tool.clone(),
        });
    }
    if payload_hash(&action.args) != action.args_sha256 {
        return Err(ActionError::ArgsChanged { id });
    }
    // #13317: classed by the stored arguments, as the proposal was.
    if class_now_for(home, &action.tool, &action.args) == WriteClass::Refused {
        return Err(ActionError::ClassRefused {
            id,
            tool: action.tool.clone(),
        });
    }
    Ok(())
}

/// Refuse an action that was approved: it ran, failed, or started with its
/// outcome unknown. A pending or declined action passes (#13369: the
/// decline step, [`super::decline`], shares it).
pub(super) fn settled(action: &StoredAction) -> Result<(), ActionError> {
    let outcome = match &action.state {
        ActionState::Pending | ActionState::Declined { .. } => return Ok(()),
        ActionState::OutcomeUnknown => "it started and its outcome is unknown".to_string(),
        ActionState::Decided(ActionOutcome::Ran { .. }) => "it ran".to_string(),
        ActionState::Decided(ActionOutcome::Failed { error }) => format!("it failed: {error}"),
    };
    Err(ActionError::AlreadyApproved {
        id: action.id.clone(),
        outcome,
    })
}

/// Refuse a Google write whose account binding is not the one it was
/// proposed under.
///
/// Why: #13317 — the owner approves a write on one account; it must never
/// run on another after a rebind.
/// What: any other write passes. A Google write with no recorded account (a
/// line from before #13317) is [`ActionError::NoRecordedAccount`]; one whose
/// `runner` binding is absent or another account is
/// [`ActionError::BindingChanged`]. Nothing is written, so the action stays
/// pending. The run itself is then held to the recorded account
/// ([`run_as_approved`]).
/// Test: `crate::ask::tests::google_writes_tests::an_approve_after_a_rebind_is_refused_and_runs_nothing`,
/// `crate::ask::tests::google_writes_tests::a_google_proposal_with_no_recorded_account_is_refused`.
fn check_binding(
    home: &AssistantHome,
    action: &StoredAction,
    runner: &dyn ActionRunner,
) -> Result<(), ActionError> {
    if !is_google_write(&action.tool) {
        return Ok(());
    }
    // #13317: fail closed on upgrade; the owner re-asks under the binding.
    let Some(was) = &action.account else {
        return Err(ActionError::NoRecordedAccount {
            id: action.id.clone(),
        });
    };
    match runner.bound_account(home) {
        Ok(now) if *was == now => Ok(()),
        _ => Err(ActionError::BindingChanged {
            id: action.id.clone(),
        }),
    }
}

/// `ta approve <instance> <id> [--yes]` for a pending write action.
///
/// Why: #13321 — the owner's one step from a proposed write to its run;
/// Touch ID per approval, second proof audience `assistant-action`; the
/// assistant process asks, and a non-Granted result approves nothing.
/// What: an id without [`ACTION_ID_PREFIX`], no store file, or an id the
/// store does not hold is [`ActionStep::NotAnAction`]. An id the handoff
/// approvals also hold is [`ActionError::Ambiguous`]. Without `yes`, the
/// review; nothing runs and no prompt shows. With `yes`: a call from inside
/// an ask turn is [`ActionError::InTurn`]; a stopped instance is refused;
/// `check` refuses an action already approved, of another instance, whose
/// tool is not an [`is_gated_write`] tool, whose arguments no longer match
/// their hash, or whose tool is now `refused`; `gate` seals a proof for that
/// copy (any [`GateError`] is [`ActionError::NotApproved`] and records
/// nothing); under the lock, `check` runs again on the stored line and any
/// change of tool, argument hash, item, thread or session against the approved
/// copy is [`ActionError::ArgsChanged`]; an `approved` line with the proof
/// is appended; `runner` runs the approved copy; a `decided` line records
/// the outcome. One approval asks for
/// presence once; a decided action asks none. #13317: before the prompt
/// and again under the lock, `check_binding` refuses a Google write whose
/// account binding changed since the proposal, and the run is held to the
/// recorded account where each tool resolves it ([`run_as_approved`]).
/// #13369: `check` refuses a declined action ([`ActionError::Declined`]),
/// before the prompt and under the lock, so a decline recorded during the
/// prompt writes no `approved` line and runs nothing.
/// Test: `crate::ask::tests::approved_write_tests::approve_runs_the_stored_arguments_once_after_presence`,
/// `crate::ask::tests::approved_write_decline_tests::approving_a_declined_action_is_refused_and_runs_nothing`,
/// `crate::ask::tests::approved_write_decline_tests::a_decline_during_the_approve_prompt_runs_nothing`,
/// `crate::ask::tests::approved_write_tests::changed_arguments_are_refused_before_any_prompt`,
/// `crate::ask::tests::approved_write_tests::a_non_granted_presence_approves_nothing`,
/// `crate::ask::tests::approved_write_tests::a_review_shows_the_action_and_runs_nothing`,
/// `crate::ask::tests::approved_write_tests::a_handoff_key_is_not_an_action`,
/// `crate::ask::tests::approved_write_tests::args_rewritten_during_the_prompt_are_refused`,
/// `crate::ask::tests::approved_write_tests::an_ask_turn_of_any_origin_cannot_approve`,
/// `crate::ask::tests::approved_write_tests::a_stored_line_naming_a_self_gated_tool_is_refused`,
/// `crate::ask::tests::google_writes_tests::an_approve_after_a_rebind_is_refused_and_runs_nothing`,
/// `crate::ask::tests::google_writes_tests::a_rebind_after_the_approve_check_sends_nothing`.
pub async fn approve_action_step(
    home: &AssistantHome,
    id: &str,
    yes: bool,
    gate: &PresenceGate<'_>,
    runner: &dyn ActionRunner,
) -> Result<ActionStep, ActionError> {
    let path = store_path(home);
    if !id.starts_with(ACTION_ID_PREFIX) || !exists(&path)? {
        return Ok(ActionStep::NotAnAction);
    }
    let log = LockedJsonl::<ActionRecord>::open(&path)
        .await
        .map_err(store_err)?;
    let Some(action) = fold(log.records()).remove(id) else {
        return Ok(ActionStep::NotAnAction);
    };
    drop(log);
    // #13321: one id never means two things to the owner.
    let handoffs = Approvals::path_for(home);
    if exists(&handoffs)? {
        let approvals = Approvals::open(&handoffs).await.map_err(store_err)?;
        if approvals.proposals().contains_key(id) {
            return Err(ActionError::Ambiguous { id: id.to_string() });
        }
    }
    if !yes {
        return Ok(ActionStep::Review(review(home, &action)));
    }
    // #13321: a tool call (any ask turn, any origin) never approves.
    if AskTurn::current_or(String::new()).from_engine() {
        return Err(ActionError::InTurn { id: id.to_string() });
    }
    if let Some(reason) = crate::lifecycle::refusal(home) {
        return Err(ActionError::Stopped(reason));
    }
    check(home, &action)?;
    check_binding(home, &action, runner)?;
    // #13321: the presence check approves this copy, and only this copy runs.
    let approved = action;
    let sender = architect::sender(home.id());
    let text = sealed_text(&approved);
    let binding = Binding {
        aud: ACTION_AUDIENCE,
        sender: &sender,
        kind: &approved.tool,
        urgent: false,
        text: &text,
    };
    let proof = request_line(&approved)
        .and_then(|line| gate.seal(home.id().as_str(), id, &line, binding))
        .map_err(|source| ActionError::NotApproved {
            id: id.to_string(),
            source,
        })?;
    // Under the lock again: a concurrent approve or a changed line wins.
    let mut log = LockedJsonl::<ActionRecord>::open(&path)
        .await
        .map_err(store_err)?;
    let Some(again) = fold(log.records()).remove(id) else {
        return Err(store_err(format!("write action `{id}` left the store")));
    };
    check(home, &again)?;
    // #13321: a line rewritten during the prompt (new args, recomputed
    // hash, or another title) is not what the owner approved.
    if sealed_text(&again) != text
        || again.thread_id != approved.thread_id
        || again.session != approved.session
    {
        return Err(ActionError::ArgsChanged { id: id.to_string() });
    }
    // #13317: a rebind or a rewritten account during the prompt runs nothing.
    if again.account != approved.account {
        return Err(ActionError::BindingChanged { id: id.to_string() });
    }
    check_binding(home, &approved, runner)?;
    log.append(ActionRecord::Approved {
        v: PENDING_ACTION_RECORD_VERSION,
        id: id.to_string(),
        at: now(),
        proof,
    })
    .map_err(store_err)?;
    drop(log);
    // #13317: a rebind during the run's setup refuses where the tool
    // resolves its account; the write runs on the recorded account or not at all.
    // #13772 fix round: an archive or label call re-reads its messages first.
    let result = match recheck(home, &approved, runner).await {
        Err(review) => trusty_code::tools::ToolResult::err(review),
        Ok(()) => run_as_approved(approved.account.clone(), runner.run(home, &approved)).await,
    };
    let outcome = if result.is_error() {
        ActionOutcome::Failed {
            error: result.content().chars().take(MAX_RESULT_CHARS).collect(),
        }
    } else {
        ActionOutcome::Ran {
            result: result.content().chars().take(MAX_RESULT_CHARS).collect(),
        }
    };
    let recorded = match LockedJsonl::<ActionRecord>::open(&path).await {
        Ok(mut log) => log.append(ActionRecord::Decided {
            v: PENDING_ACTION_RECORD_VERSION,
            id: id.to_string(),
            at: now(),
            outcome: outcome.clone(),
            declined: None,
        }),
        Err(e) => Err(e),
    };
    if let Err(e) = recorded {
        return Err(ActionError::OutcomeNotRecorded {
            id: id.to_string(),
            reason: e.to_string(),
        });
    }
    match outcome {
        ActionOutcome::Ran { .. } => Ok(ActionStep::Ran {
            id: id.to_string(),
            tool: approved.tool,
            result: result.content().to_string(),
        }),
        ActionOutcome::Failed { error } => Err(ActionError::ToolFailed {
            id: id.to_string(),
            tool: approved.tool,
            error,
        }),
    }
}
