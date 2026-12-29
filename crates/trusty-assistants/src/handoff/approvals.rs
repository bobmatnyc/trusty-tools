//! Approval-gated handoffs: the ask path proposes, the owner approves
//! (#12453, M3.3).
//!
//! Why: an assistant may suggest handing a task to tc or tm, but only the
//! owner may start that work. The ask tool therefore writes a pending
//! proposal and nothing else; `ta approve <instance> <key>` is the one path
//! from a proposal to [`super::handoff`].
//! What: [`Approvals`] over `<home>/stores/approvals.jsonl`, append-only and
//! exclusively locked ([`super::ledger::LockedJsonl`], the handoff ledger's
//! format). [`propose`] records key, target, project dir, task text and the
//! task's SHA-256. [`approve`] replays a dispatched proposal's first handle and
//! refuses an unknown key, a proposal with an unknown outcome, a
//! stored hash that does not match the stored task, an unset project dir, or
//! a project dir that changed since the proposal; only then does it call
//! [`super::handoff`] with the proposal's key and target and record the
//! outcome. The handoff ledger's key replay means a decision lost to a crash
//! never dispatches twice. [`approve_step`] is `ta approve`: without `--yes`
//! it only shows the proposal.
//! #12453 M22: an `architect` proposal needs no project dir; it freezes an
//! [`ArchitectEnvelope`] (origin and authority), and approve sends the
//! envelope's message. A failed send is recorded `failed`, never sent, and
//! approving the same key again retries it.
//! #13004: [`approve`] runs the [`PresenceGate`] before any dispatch; a
//! result other than Granted records and sends nothing, and the sealed
//! [`ApprovalProof`] rides on the `decided` line.
//! #13006: the proof is sent with the Architect message; the `decided` line
//! keeps an audit copy only.
//! #13350: [`super::decline`] records the owner's decline as a `decided`
//! line marked `declined`; [`approve`] refuses a declined key.
//! Test: `super::tests::approval_tests` — the whole module.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::approval_gate::{GateError, PresenceGate, needs_escape, shown};
use super::architect::{self, ArchitectEnvelope, HandoffOrigin};
use super::decline::Declined;
use super::isolation::{ProjectDirRefusal, required_project_dir};
use super::ledger::{JsonlRecord, LockedJsonl, now};
use super::proof::{ApprovalProof, Binding};
use super::{
    Clients, HandoffArgs, HandoffError, HandoffReport, Target, handoff_with_proof, validate_key,
};
use crate::ask::approval::prompt::handoff_line;
use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;

/// File name of the approvals ledger inside the home's `stores/` directory.
pub const APPROVALS_FILE: &str = "approvals.jsonl";

/// Record format version written by this build.
pub const APPROVAL_RECORD_VERSION: u32 = 1;

/// The `outcome_unknown` error text a decline's `decided` line carries.
///
/// Why: #13350 — an older binary has no decline; it reads this line as a
/// final unknown outcome, so it refuses to approve the key.
pub const DECLINED_OUTCOME: &str = "declined by the owner; nothing was dispatched";

/// One approvals ledger line.
/// Test: `super::tests::approval_tests::approve_dispatches_the_proposal_once`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApprovalRecord {
    /// Written by the ask tool. Nothing is dispatched.
    Proposed {
        v: u32,
        key: String,
        at: String,
        target: Target,
        /// #12453 M22: absent for an `architect` proposal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_dir: Option<PathBuf>,
        task: String,
        /// Lower-case hex SHA-256 of `task`.
        task_sha256: String,
        /// #12453 M22: an `architect` proposal's origin and authority.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        architect: Option<ArchitectEnvelope>,
    },
    /// Written by `ta approve` after the handoff returned.
    Decided {
        v: u32,
        key: String,
        at: String,
        result: Decision,
        /// #13004: the proof sealed after the owner's presence check.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<ApprovalProof>,
        /// #13350: set on the line that records the owner's decline.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        declined: Option<Declined>,
    },
}

impl JsonlRecord for ApprovalRecord {
    const VERSION: u32 = APPROVAL_RECORD_VERSION;
    fn version(&self) -> u32 {
        match self {
            Self::Proposed { v, .. } | Self::Decided { v, .. } => *v,
        }
    }
}

/// What an approved handoff produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Decision {
    /// The target took the work; `replayed` when the handoff ledger already
    /// held the key and nothing was sent again.
    Dispatched { handle: String, replayed: bool },
    /// Nothing was dispatched; approving again retries.
    Failed { error: String },
    /// The work may or may not have been dispatched. Final.
    OutcomeUnknown { error: String },
}

impl Decision {
    /// Whether a later approve must refuse: a dispatch or an unknown outcome.
    pub fn is_final(&self) -> bool {
        !matches!(self, Self::Failed { .. })
    }

    pub(crate) fn describe(&self) -> String {
        match self {
            Self::Dispatched { handle, .. } => format!("dispatched as `{handle}`"),
            Self::Failed { error } => format!("failed: {error}"),
            Self::OutcomeUnknown { error } => format!("outcome_unknown: {error}"),
        }
    }
}

/// One key's proposal, folded with its latest decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub target: Target,
    pub project_dir: Option<PathBuf>,
    pub task: String,
    pub task_sha256: String,
    pub architect: Option<ArchitectEnvelope>,
    /// `None` while pending.
    pub decision: Option<Decision>,
    /// #13350: when the owner declined it; `None` when not declined.
    pub declined_at: Option<String>,
}

/// What [`propose`] reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProposalReport {
    pub key: String,
    pub target: Target,
    pub project_dir: Option<PathBuf>,
    /// False when the same proposal was already recorded under this key.
    pub created: bool,
}

/// A proposal that was not recorded, or an approval that did not dispatch.
#[derive(Debug, Error)]
pub enum ApprovalError {
    /// The instance has no `project_dir`; nothing may be handed off.
    #[error(
        "instance `{instance}` has no project_dir set; set one before handing work off (nothing was proposed or dispatched)"
    )]
    ProjectDirUnset { instance: String },
    /// See #12453: the `project_dir` is not an isolated coding directory.
    #[error(
        "instance `{instance}` cannot hand work off: {reason}; give it its own existing project directory (nothing was proposed or dispatched)"
    )]
    ProjectDirNotIsolated {
        instance: String,
        #[source]
        reason: ProjectDirRefusal,
    },
    /// No proposal carries this key.
    #[error("no proposal with key `{key}`")]
    UnknownProposal { key: String },
    /// #13350: the owner declined the proposal; it never dispatches.
    #[error("proposal `{key}` was declined by the owner; nothing was dispatched")]
    Declined { key: String },
    /// #13350: the decline could not be written; the proposal is not declined.
    #[error(
        "proposal `{key}` was not declined: {source}; it is still pending and nothing was handed off"
    )]
    DeclineNotRecorded {
        key: String,
        #[source]
        source: HandoffError,
    },
    /// The proposal was already approved and its outcome is unknown.
    #[error("proposal `{key}` was already approved: {outcome}")]
    AlreadyDecided { key: String, outcome: String },
    /// The stored task no longer matches the hash recorded with it.
    #[error("proposal `{key}`: the task does not match its recorded hash; refusing to dispatch")]
    TaskHashMismatch { key: String },
    /// The instance's project dir changed after the proposal.
    #[error(
        "proposal `{key}` was made for project `{}`, but the instance now points at `{}`; propose again",
        proposed.display(), current.display()
    )]
    ProjectChanged {
        key: String,
        proposed: PathBuf,
        current: PathBuf,
    },
    /// The key was proposed before with a different target, task or project.
    #[error("proposal key `{key}` was already used for a different target, task or project")]
    KeyConflict { key: String },
    /// The Architect would refuse the message; nothing was proposed.
    #[error("the Architect would refuse this handoff ({reason}); nothing was proposed")]
    ArchitectRefusal { reason: String },
    /// #13004: the presence gate sealed no proof; nothing was recorded or sent.
    #[error("proposal `{key}` was not approved: {source}")]
    NotApproved {
        key: String,
        #[source]
        source: GateError,
    },
    /// An `architect` proposal on disk has no envelope; nothing is sent.
    #[error("proposal `{key}` names the Architect but records no origin or authority")]
    EnvelopeMissing { key: String },
    /// The handoff itself, or a ledger, failed.
    #[error(transparent)]
    Handoff(#[from] HandoffError),
    /// The handoff returned but its decision could not be recorded; approving
    /// again replays the handoff ledger and dispatches nothing new.
    #[error("proposal `{key}` was handed off, but the decision could not be recorded: {source}")]
    DecisionNotRecorded {
        key: String,
        #[source]
        source: HandoffError,
    },
}

/// One instance's approvals ledger, locked for as long as this value lives.
/// Test: `super::tests::approval_tests` — the whole module.
#[derive(Debug)]
pub struct Approvals {
    log: LockedJsonl<ApprovalRecord>,
}

impl Approvals {
    /// The approvals path of `home`. Touches no filesystem.
    pub fn path_for(home: &AssistantHome) -> PathBuf {
        home.stores_dir().join(APPROVALS_FILE)
    }

    /// Open (creating) and exclusively lock the approvals ledger at `path`.
    /// Test: `super::tests::approval_tests::approving_twice_replays_the_first_result_without_a_second_dispatch`.
    pub async fn open(path: &Path) -> Result<Self, HandoffError> {
        Ok(Self {
            log: LockedJsonl::open(path).await?,
        })
    }

    /// Every key's proposal: the first `proposed` line for the key, with the
    /// latest `decided` line after it. A decision with no proposal is ignored.
    /// Test: `super::tests::approval_tests::a_lost_decision_replays_without_a_second_dispatch`.
    pub fn proposals(&self) -> HashMap<String, Proposal> {
        fold_proposals(self.log.records())
    }

    pub(crate) fn append(&mut self, record: ApprovalRecord) -> Result<(), HandoffError> {
        self.log.append(record)
    }
}

/// Every key's proposal in `records`, folded as [`Approvals::proposals`].
///
/// Why: #12797 — `ta handoff --status` folds the file read without its lock,
/// so asking never creates, locks or writes the approvals ledger.
/// Test: `super::tests::status_tests::status_reads_both_ledgers_and_changes_no_byte`.
pub(crate) fn fold_proposals(records: &[ApprovalRecord]) -> HashMap<String, Proposal> {
    let mut out: HashMap<String, Proposal> = HashMap::new();
    for record in records {
        match record {
            ApprovalRecord::Proposed {
                key,
                target,
                project_dir,
                task,
                task_sha256,
                architect,
                ..
            } => {
                out.entry(key.clone()).or_insert_with(|| Proposal {
                    target: *target,
                    project_dir: project_dir.clone(),
                    task: task.clone(),
                    task_sha256: task_sha256.clone(),
                    architect: architect.clone(),
                    decision: None,
                    declined_at: None,
                });
            }
            ApprovalRecord::Decided {
                key,
                at,
                result,
                declined,
                ..
            } => {
                if let Some(p) = out.get_mut(key) {
                    p.decision = Some(result.clone());
                    // #13350: the latest decided line says whether it is declined.
                    p.declined_at = declined.as_ref().map(|_| at.clone());
                }
            }
        }
    }
    out
}

/// Lower-case hex SHA-256 of `task`.
pub fn task_hash(task: &str) -> String {
    format!("{:x}", Sha256::digest(task.as_bytes()))
}

/// The instance's frozen Architect envelope: the ask origin and the
/// configured `[architect] authority`.
fn architect_envelope(home: &AssistantHome) -> Result<ArchitectEnvelope, ApprovalError> {
    let authority = match read_home_config(home).map_err(HandoffError::Config)? {
        Some(config) => config
            .architect
            .authority(&home.config_path())
            .map_err(HandoffError::Config)?,
        None => Default::default(),
    };
    Ok(ArchitectEnvelope {
        origin: HandoffOrigin::ask(home.id()),
        authority,
    })
}

/// Record a pending handoff proposal. Never dispatches.
///
/// Why: #12453 M10 — the ask tool's only effect.
/// What: refuses an empty task, a bad key and, for tm or tc, an unset
/// project dir; mints a UUID key when none is given. #12453 M22: an
/// `architect` proposal records an [`ArchitectEnvelope`] instead, and is
/// refused when the Architect would refuse its message. Under the approvals
/// lock, the same key with the same target, task and project returns the recorded proposal
/// (`created: false`); with anything different it is
/// [`ApprovalError::KeyConflict`]. Otherwise appends one `proposed` line.
/// #12453: `user_home` is the caller's, from [`super::isolation::user_home`]
/// in production; the tm or tc project check reads no `$HOME`.
/// Test: `ask::tests::tools_tests::propose_handoff_writes_only_a_pending_proposal`,
/// `super::tests::approval_tests::an_unset_project_dir_is_refused_by_propose_and_approve`,
/// `super::tests::approval_tests::a_reused_proposal_key_must_match`,
/// `super::tests::architect_tests::an_architect_proposal_sends_once_on_approve`,
/// `super::tests::architect_tests::a_message_the_architect_would_refuse_is_never_proposed`.
pub async fn propose(
    home: &AssistantHome,
    // See #12453: passed down, never read from the process.
    user_home: Option<&Path>,
    target: Target,
    key: Option<&str>,
    task: &str,
) -> Result<ProposalReport, ApprovalError> {
    if task.trim().is_empty() {
        return Err(HandoffError::EmptyTask.into());
    }
    let key = match key {
        Some(key) => validate_key(key)?,
        None => uuid::Uuid::new_v4().to_string(),
    };
    // #12453 M22: the Architect needs no project dir; its envelope is frozen
    // here, and a message it would refuse is never recorded.
    let (project_dir, architect) = match target {
        Target::Architect => {
            let envelope = architect_envelope(home)?;
            let message = envelope.message(home.id(), &key, task);
            if let Some(reason) = ArchitectEnvelope::refusal(&message) {
                return Err(ApprovalError::ArchitectRefusal { reason });
            }
            (None, Some(envelope))
        }
        // See #12453: the caller's user home, never `$HOME`.
        Target::Tm | Target::Tc => (Some(required_project_dir(home, user_home)?), None),
    };
    let task_sha256 = task_hash(task);
    let mut approvals = Approvals::open(&Approvals::path_for(home)).await?;
    if let Some(found) = approvals.proposals().remove(&key) {
        if found.target != target
            || found.task_sha256 != task_sha256
            || found.project_dir != project_dir
        {
            return Err(ApprovalError::KeyConflict { key });
        }
        return Ok(ProposalReport {
            key,
            target,
            project_dir,
            created: false,
        });
    }
    approvals.append(ApprovalRecord::Proposed {
        v: APPROVAL_RECORD_VERSION,
        key: key.clone(),
        at: now(),
        target,
        project_dir: project_dir.clone(),
        task: task.to_string(),
        task_sha256,
        architect,
    })?;
    Ok(ProposalReport {
        key,
        target,
        project_dir,
        created: true,
    })
}

/// Approve the proposal `key` and hand it off.
///
/// What, under the approvals lock: refuse an unknown key, a stored hash that
/// does not match the stored task, for tm or tc an unset project dir or one
/// changed since the proposal, and a proposal whose outcome is unknown (the
/// error names it). #12453 M22: an `architect` proposal sends its envelope's
/// message instead of the bare task. A proposal already dispatched returns
/// its first handle with `replayed: true` and dispatches nothing. Then run [`super::handoff`] with the
/// proposal's key, target and task, and append the decision. A failed
/// dispatch may be approved again; the handoff ledger replays a key it
/// already dispatched instead of sending it twice.
/// #12453: a stopped instance is refused first, as [`HandoffError::Stopped`],
/// before the approvals file opens, the gate prompts or anything is written.
/// #13004: just before the dispatch, `gate` must seal a proof; any
/// [`GateError`] is [`ApprovalError::NotApproved`] with nothing sent or
/// recorded. One approval asks for presence once; a replay or a decided
/// proposal returns before the gate and asks none.
/// #13006: the proof binds the target as `aud` and the exact text handed to
/// the client (the envelope message for the Architect), and is sealed fresh
/// for each attempt. An Architect send carries it as the `proof` argument;
/// the `decided` line keeps a copy for audit, and nothing reads it back.
/// The prompt names the stored target, then the stored task (`handoff_line`).
/// #13350: a declined key is [`ApprovalError::Declined`], right after the
/// unknown-key check; nothing is prompted, sent or written.
/// Test: `super::tests::approval_tests::approve_dispatches_the_proposal_once`,
/// `super::tests::decline_tests::approving_a_declined_key_is_refused_and_sends_nothing`,
/// `super::tests::decline_tests::a_decline_racing_an_approve_resolves_to_one_outcome`,
/// `super::tests::proof_tests::approve_records_a_verifiable_proof_on_the_decision`,
/// `super::tests::proof_tests::one_approval_checks_presence_exactly_once`,
/// `super::tests::proof_tests::the_handoff_prompt_names_the_target_and_the_task`,
/// `super::tests::proof_tests::a_replayed_or_decided_proposal_never_checks_presence`,
/// `super::tests::proof_tests::a_retry_after_a_failed_send_checks_presence_again`,
/// `super::tests::proof_tests::a_refused_gate_records_and_sends_nothing`,
/// `super::tests::approval_tests::a_tm_proposal_dispatches_to_tm_on_approve`,
/// `super::tests::approval_tests::a_changed_task_hash_is_refused_at_approve`,
/// `super::tests::approval_tests::a_lost_decision_replays_without_a_second_dispatch`,
/// `super::tests::approval_tests::approving_twice_replays_the_first_result_without_a_second_dispatch`,
/// `super::tests::approval_tests::an_unset_project_dir_is_refused_by_propose_and_approve`,
/// `super::tests::architect_tests::a_failed_architect_send_stays_pending_and_a_retry_sends_it`,
/// `super::tests::proof_v2_tests::the_seal_covers_the_envelope_handed_to_the_client`,
/// `super::tests::proof_v2_tests::a_retry_carries_a_fresh_proof_and_no_key_conflict`,
/// `super::tests::proof_v2_tests::every_refusal_sends_nothing_and_records_nothing`,
/// `super::tests::proof_tests::a_stopped_instance_refuses_approve_before_any_prompt_or_write`,
/// `super::tests::cancel_tests::a_cancelled_key_never_dispatches_or_replays`.
pub async fn approve(
    home: &AssistantHome,
    // See #12453: as in [`propose`], the caller's user home.
    user_home: Option<&Path>,
    key: &str,
    clients: Clients<'_>,
    gate: &PresenceGate<'_>,
) -> Result<HandoffReport, ApprovalError> {
    // #12453: a stopped instance dispatches nothing, replay included. Checked
    // before the approvals file opens, so no presence prompt or write follows.
    if let Some(reason) = crate::lifecycle::refusal(home) {
        return Err(HandoffError::Stopped(reason).into());
    }
    let key = validate_key(key)?;
    let mut approvals = Approvals::open(&Approvals::path_for(home)).await?;
    let Some(proposal) = approvals.proposals().remove(&key) else {
        return Err(ApprovalError::UnknownProposal { key });
    };
    // #13350: a declined key never dispatches; checked under the same lock.
    if proposal.declined_at.is_some() {
        return Err(ApprovalError::Declined { key });
    }
    if task_hash(&proposal.task) != proposal.task_sha256 {
        return Err(ApprovalError::TaskHashMismatch { key });
    }
    let request = handoff_line(proposal.target.as_str(), &proposal.task);
    // #12453 M22: an Architect proposal sends its envelope's message and
    // needs no project dir; tm and tc keep the project checks.
    let task = match (proposal.target, &proposal.architect) {
        (Target::Architect, Some(envelope)) => envelope.message(home.id(), &key, &proposal.task),
        (Target::Architect, None) => return Err(ApprovalError::EnvelopeMissing { key }),
        (Target::Tm | Target::Tc, _) => {
            // See #12453: the caller's user home, never `$HOME`.
            let current = required_project_dir(home, user_home)?;
            if proposal.project_dir.as_ref() != Some(&current) {
                return Err(ApprovalError::ProjectChanged {
                    key,
                    proposed: proposal.project_dir.unwrap_or_default(),
                    current,
                });
            }
            proposal.task
        }
    };
    // #12797: a cancelled key neither replays nor dispatches; no prompt follows.
    super::cancel::refuse_cancelled(home, &key)?;
    match proposal.decision {
        // #12453 AC2: a dispatched key replays its first result; no second dispatch.
        Some(Decision::Dispatched { handle, .. }) => {
            return Ok(HandoffReport {
                key,
                target: proposal.target,
                handle,
                tm_session: None,
                replayed: true,
            });
        }
        Some(decision) if decision.is_final() => {
            return Err(ApprovalError::AlreadyDecided {
                key,
                outcome: decision.describe(),
            });
        }
        _ => {}
    }
    // #13004: no proof, no dispatch and no `decided` line.
    // #13006: sealed fresh for this attempt over the exact text dispatched,
    // for this target; only the Architect's call carries it.
    let sender = architect::sender(home.id());
    let kind = match proposal.target {
        Target::Architect => architect::SEND_KIND,
        Target::Tm | Target::Tc => "",
    };
    let binding = Binding {
        aud: proposal.target.as_str(),
        sender: &sender,
        kind,
        urgent: false,
        text: &task,
    };
    let not_approved = |source| ApprovalError::NotApproved {
        key: key.clone(),
        source,
    };
    let proof = gate
        .seal(home.id().as_str(), &key, &request, binding)
        .map_err(not_approved)?;
    let wire = match proposal.target {
        Target::Architect => Some(
            proof
                .to_wire()
                .map_err(|e| not_approved(GateError::Seal(e)))?,
        ),
        Target::Tm | Target::Tc => None,
    };
    let args = HandoffArgs {
        instance: home.id().to_string(),
        target: proposal.target,
        key: Some(key.clone()),
        task,
    };
    let result = handoff_with_proof(home, &args, wire.as_deref(), clients).await;
    let decision = match &result {
        Ok(report) => Decision::Dispatched {
            handle: report.handle.clone(),
            replayed: report.replayed,
        },
        // Only these two may have reached the target; every other error
        // stopped before the dispatch, so a later approve may retry.
        Err(
            e @ (HandoffError::OutcomeUnknown { .. } | HandoffError::CompletionNotRecorded { .. }),
        ) => Decision::OutcomeUnknown {
            error: e.to_string(),
        },
        Err(HandoffError::Failed { detail, .. }) => Decision::Failed {
            error: detail.clone(),
        },
        Err(e) => Decision::Failed {
            error: e.to_string(),
        },
    };
    let recorded = approvals.append(ApprovalRecord::Decided {
        v: APPROVAL_RECORD_VERSION,
        key: key.clone(),
        at: now(),
        result: decision,
        proof: Some(proof),
        declined: None,
    });
    match (result, recorded) {
        (Ok(report), Ok(())) => Ok(report),
        (Ok(_), Err(source)) => Err(ApprovalError::DecisionNotRecorded { key, source }),
        (Err(e), _) => Err(e.into()),
    }
}

/// What `ta approve` produced: a review of the proposal, or a dispatch.
#[derive(Debug)]
pub enum ApproveStep {
    /// No `--yes`: the proposal, rendered for the owner. Nothing dispatched.
    Review(String),
    /// `--yes`: the handoff's report from [`approve`].
    Dispatched(HandoffReport),
}

/// The stderr line `ta approve --yes` prints when `key` was already sent.
///
/// Why: #13006 — the key reaches the owner's terminal, so it is escaped.
/// Test: `super::tests::approval_tests::a_replayed_notice_escapes_a_bidi_key`.
pub fn replayed_notice(key: &str) -> String {
    format!(
        "key `{}` was already sent; nothing new was sent",
        shown(key)
    )
}

/// `error` as `ta approve` and `ta handoff` show it on the owner's terminal.
///
/// Why: #13006 — an error message can hold a proposal key or task.
/// What: rebuilds the error chain with each message escaped line by line by
/// [`shown`], so the `Caused by:` layout is kept; the original error values,
/// their `Display` text and every stored string are not changed. A
/// [`NoResult`](super::status::NoResult) is returned unchanged.
/// Test: `super::tests::approval_tests::an_error_line_escapes_a_bidi_key`,
/// `handoff_result_exits_3_for_no_result_and_0_for_a_finished_key`
/// (`tests/handoff_cli.rs`).
pub fn shown_error(error: anyhow::Error) -> anyhow::Error {
    // #12797: keep the type the binary maps to exit 3; its text is fixed ASCII.
    // #13648: the same for the type it maps to exit 4.
    if error.is::<super::status::NoResult>() || error.is::<super::status::StateUnavailable>() {
        return error;
    }
    let mut messages: Vec<String> = error.chain().map(|e| shown_lines(&e.to_string())).collect();
    let mut out = anyhow::Error::msg(messages.pop().unwrap_or_default());
    while let Some(outer) = messages.pop() {
        out = out.context(outer);
    }
    out
}

/// `report` as the one JSON line `ta approve --yes` and `ta handoff` print.
///
/// Why: #13006 — serde_json leaves bidirectional and other invisible
/// characters raw, so a key could reorder or hide text on the terminal.
/// What: `serde_json::to_string`, then every character [`needs_escape`] names
/// written as JSON `\uXXXX` escapes (a surrogate pair above U+FFFF). The JSON
/// decodes to the same values; ASCII-only output is byte-identical.
/// Test: `super::tests::approval_tests::a_report_json_escapes_a_bidi_key`,
/// `super::tests::approval_tests::an_ascii_report_json_is_unchanged`,
/// `super::tests::approval_tests::a_report_json_escapes_above_u_ffff_as_a_surrogate_pair`.
pub fn report_json(report: &HandoffReport) -> serde_json::Result<String> {
    escaped_json(report)
}

/// `value` as one JSON line with every [`needs_escape`] character written as
/// a JSON escape; [`report_json`] for any value (#13321: `ta approve` for a
/// write action).
/// Test: `super::tests::approval_tests::a_report_json_escapes_a_bidi_key`.
pub fn escaped_json<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<String> {
    let json = serde_json::to_string(value)?;
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if needs_escape(c) {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

/// `result` with its error, if any, passed through [`shown_error`].
pub fn shown_result<T>(result: anyhow::Result<T>) -> anyhow::Result<T> {
    result.map_err(shown_error)
}

/// `text` escaped by [`shown`] one line at a time, line breaks kept.
// #12797: crate-visible so `--result` escapes output the same way.
pub(crate) fn shown_lines(text: &str) -> String {
    text.split('\n').map(shown).collect::<Vec<_>>().join("\n")
}

/// `ta approve`: review the proposal without `yes`, dispatch it with `yes`.
///
/// Why: #12453 — the owner must see what an assistant proposed before
/// anything is handed off; a bare approve is a review, never a dispatch.
/// What: with `yes`, runs [`approve`] behind `gate` (#13004). Without it,
/// never calls `gate`; it reads the proposal under
/// the approvals lock and renders its key, target, project dir, status and
/// task, with the line to re-run with `--yes`. #13006: the key and each line
/// of the task are shown through [`shown`]. It calls no client and never
/// opens the handoff ledger. An unknown key is
/// [`ApprovalError::UnknownProposal`]. #13350: a declined proposal's status
/// reads `declined at <time>`.
/// Test: `super::tests::approval_tests::approve_without_yes_shows_the_proposal_and_dispatches_nothing`,
/// `super::tests::decline_tests::a_decline_survives_a_reopen_of_the_store`,
/// `super::tests::approval_tests::the_review_escapes_control_characters_in_the_task`.
pub async fn approve_step(
    home: &AssistantHome,
    // See #12453: handed to [`approve`]; the review reads no project check.
    user_home: Option<&Path>,
    key: &str,
    yes: bool,
    clients: Clients<'_>,
    gate: &PresenceGate<'_>,
) -> Result<ApproveStep, ApprovalError> {
    if yes {
        return Ok(ApproveStep::Dispatched(
            approve(home, user_home, key, clients, gate).await?,
        ));
    }
    let key = validate_key(key)?;
    let approvals = Approvals::open(&Approvals::path_for(home)).await?;
    let Some(proposal) = approvals.proposals().remove(&key) else {
        return Err(ApprovalError::UnknownProposal { key });
    };
    // #13350: a declined proposal says so, not its stand-in outcome.
    let status = match (&proposal.declined_at, &proposal.decision) {
        (Some(at), _) => format!("declined at {at}"),
        (None, decision) => decision
            .as_ref()
            .map_or_else(|| "pending".to_string(), Decision::describe),
    };
    // #12453 M22: an Architect proposal shows the exact message it sends.
    let task = match &proposal.architect {
        Some(envelope) => envelope.message(home.id(), &key, &proposal.task),
        None => proposal.task,
    };
    // #13006: escape what is shown, line by line; the stored task is unchanged.
    let task = shown_lines(&task);
    let key = shown(&key);
    Ok(ApproveStep::Review(format!(
        "key: {key}\ntarget: {target}\nproject_dir: {dir}\nstatus: {status}\ntask:\n{task}\n\n\
         Nothing was dispatched. To dispatch it, re-run with --yes: {bin} approve {instance} {key} --yes\n",
        target = proposal.target.as_str(),
        dir = proposal
            .project_dir
            .as_ref()
            .map_or_else(|| "(none)".to_string(), |d| d.display().to_string()),
        bin = env!("TA_BIN_NAME"),
        instance = home.id(),
    )))
}
