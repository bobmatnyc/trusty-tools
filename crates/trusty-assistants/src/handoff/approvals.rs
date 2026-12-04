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
//! Test: `super::tests::approval_tests` — the whole module.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::ledger::{JsonlRecord, LockedJsonl, now};
use super::{
    Clients, HandoffArgs, HandoffError, HandoffReport, Target, handoff, project_dir, validate_key,
};
use crate::assistants::AssistantHome;

/// File name of the approvals ledger inside the home's `stores/` directory.
pub const APPROVALS_FILE: &str = "approvals.jsonl";

/// Record format version written by this build.
pub const APPROVAL_RECORD_VERSION: u32 = 1;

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
        project_dir: PathBuf,
        task: String,
        /// Lower-case hex SHA-256 of `task`.
        task_sha256: String,
    },
    /// Written by `ta approve` after the handoff returned.
    Decided {
        v: u32,
        key: String,
        at: String,
        result: Decision,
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

    fn describe(&self) -> String {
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
    pub project_dir: PathBuf,
    pub task: String,
    pub task_sha256: String,
    /// `None` while pending.
    pub decision: Option<Decision>,
}

/// What [`propose`] reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProposalReport {
    pub key: String,
    pub target: Target,
    pub project_dir: PathBuf,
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
    /// No proposal carries this key.
    #[error("no proposal with key `{key}`")]
    UnknownProposal { key: String },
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
        let mut out: HashMap<String, Proposal> = HashMap::new();
        for record in self.log.records() {
            match record {
                ApprovalRecord::Proposed {
                    key,
                    target,
                    project_dir,
                    task,
                    task_sha256,
                    ..
                } => {
                    out.entry(key.clone()).or_insert_with(|| Proposal {
                        target: *target,
                        project_dir: project_dir.clone(),
                        task: task.clone(),
                        task_sha256: task_sha256.clone(),
                        decision: None,
                    });
                }
                ApprovalRecord::Decided { key, result, .. } => {
                    if let Some(p) = out.get_mut(key) {
                        p.decision = Some(result.clone());
                    }
                }
            }
        }
        out
    }

    fn append(&mut self, record: ApprovalRecord) -> Result<(), HandoffError> {
        self.log.append(record)
    }
}

/// Lower-case hex SHA-256 of `task`.
pub fn task_hash(task: &str) -> String {
    format!("{:x}", Sha256::digest(task.as_bytes()))
}

/// The instance's project dir, or [`ApprovalError::ProjectDirUnset`].
fn required_project_dir(home: &AssistantHome) -> Result<PathBuf, ApprovalError> {
    project_dir(home)?.ok_or_else(|| ApprovalError::ProjectDirUnset {
        instance: home.id().to_string(),
    })
}

/// Record a pending handoff proposal. Never dispatches.
///
/// Why: #12453 M10 — the ask tool's only effect.
/// What: refuses an empty task, a bad key and an unset project dir; mints a
/// UUID key when none is given. Under the approvals lock, the same key with
/// the same target, task and project returns the recorded proposal
/// (`created: false`); with anything different it is
/// [`ApprovalError::KeyConflict`]. Otherwise appends one `proposed` line.
/// Test: `ask::tests::tools_tests::propose_handoff_writes_only_a_pending_proposal`,
/// `super::tests::approval_tests::an_unset_project_dir_is_refused_by_propose_and_approve`,
/// `super::tests::approval_tests::a_reused_proposal_key_must_match`.
pub async fn propose(
    home: &AssistantHome,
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
    let project_dir = required_project_dir(home)?;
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
/// What, under the approvals lock: refuse an unset project dir, an unknown
/// key, a stored hash that does not match the stored task, a project dir
/// changed since the proposal, and a proposal whose outcome is unknown (the
/// error names it). A proposal already dispatched returns its first handle
/// with `replayed: true` and dispatches nothing. Then run [`super::handoff`] with the
/// proposal's key, target and task, and append the decision. A failed
/// dispatch may be approved again; the handoff ledger replays a key it
/// already dispatched instead of sending it twice.
/// Test: `super::tests::approval_tests::approve_dispatches_the_proposal_once`,
/// `super::tests::approval_tests::a_tm_proposal_dispatches_to_tm_on_approve`,
/// `super::tests::approval_tests::a_changed_task_hash_is_refused_at_approve`,
/// `super::tests::approval_tests::a_lost_decision_replays_without_a_second_dispatch`,
/// `super::tests::approval_tests::approving_twice_replays_the_first_result_without_a_second_dispatch`,
/// `super::tests::approval_tests::an_unset_project_dir_is_refused_by_propose_and_approve`.
pub async fn approve(
    home: &AssistantHome,
    key: &str,
    clients: Clients<'_>,
) -> Result<HandoffReport, ApprovalError> {
    let key = validate_key(key)?;
    let current = required_project_dir(home)?;
    let mut approvals = Approvals::open(&Approvals::path_for(home)).await?;
    let Some(proposal) = approvals.proposals().remove(&key) else {
        return Err(ApprovalError::UnknownProposal { key });
    };
    if task_hash(&proposal.task) != proposal.task_sha256 {
        return Err(ApprovalError::TaskHashMismatch { key });
    }
    if proposal.project_dir != current {
        return Err(ApprovalError::ProjectChanged {
            key,
            proposed: proposal.project_dir,
            current,
        });
    }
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
    let args = HandoffArgs {
        instance: home.id().to_string(),
        target: proposal.target,
        key: Some(key.clone()),
        task: proposal.task,
    };
    let result = handoff(home, &args, clients).await;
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

/// `ta approve`: review the proposal without `yes`, dispatch it with `yes`.
///
/// Why: #12453 — the owner must see what an assistant proposed before
/// anything is handed off; a bare approve is a review, never a dispatch.
/// What: with `yes`, runs [`approve`]. Without it, reads the proposal under
/// the approvals lock and renders its key, target, project dir, status and
/// task, with the line to re-run with `--yes`. It calls no client and never
/// opens the handoff ledger. An unknown key is
/// [`ApprovalError::UnknownProposal`].
/// Test: `super::tests::approval_tests::approve_without_yes_shows_the_proposal_and_dispatches_nothing`.
pub async fn approve_step(
    home: &AssistantHome,
    key: &str,
    yes: bool,
    clients: Clients<'_>,
) -> Result<ApproveStep, ApprovalError> {
    if yes {
        return Ok(ApproveStep::Dispatched(approve(home, key, clients).await?));
    }
    let key = validate_key(key)?;
    let approvals = Approvals::open(&Approvals::path_for(home)).await?;
    let Some(proposal) = approvals.proposals().remove(&key) else {
        return Err(ApprovalError::UnknownProposal { key });
    };
    let status = proposal
        .decision
        .as_ref()
        .map_or_else(|| "pending".to_string(), Decision::describe);
    Ok(ApproveStep::Review(format!(
        "key: {key}\ntarget: {target}\nproject_dir: {dir}\nstatus: {status}\ntask:\n{task}\n\n\
         Nothing was dispatched. To dispatch it, re-run with --yes: {bin} approve {instance} {key} --yes\n",
        target = proposal.target.as_str(),
        dir = proposal.project_dir.display(),
        task = proposal.task,
        bin = env!("TA_BIN_NAME"),
        instance = home.id(),
    )))
}
