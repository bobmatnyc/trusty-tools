//! The rule gate: refuse a business-rule change without a signed approval.
//!
//! Why: an agent can change a rule and its tests together, so green tests do
//! not show that anyone approved the new results. The gate compares the
//! results of a candidate commit with a signed baseline and signed examples.
//! What: [`check`] runs six checks in order and stops at the first that finds
//! something: 1 the signature, expiry and digests of the policy; 2 rules that
//! contradict each other; 3 changed paths no surface names; 4 changes to
//! locked paths; 5 every signed example; 6 every result that differs from the
//! baseline, or that an exempt file changes. That is the results-only check,
//! which the caller must ask for. The normal check needs a pin and replaces
//! check 4 by two more, before any candidate code runs: 7 the rule register of
//! both commits; 8 a signed approval of exactly the changes between them, or an
//! exact rollback to the one previous version the pin names. The pin is a host file, so neither the candidate nor the policy folder turns
//! them off. [`approval_text`] prints what check 8 wants signed. No model, no daemon and no network is used. The adapter runs
//! candidate code with the caller's rights: this is not a sandbox. See
//! `docs/reference/rule-gate.md`.
//! Test: `tests/rule_gate_check.rs` and `tests/rule_gate_exact.rs` end to end; each submodule has unit tests.

mod adapter;
mod approval;
mod changes;
mod error;
mod git;
mod host;
mod pin;
mod policy;
mod policy_files;
mod record;
mod register;
mod rollback;
mod signature;
mod stop;
mod verdict;

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use approval::{Approval, Change, State};
pub use error::{EXIT_REFUSED, EXIT_TOOL_ERROR, GateError, Refusal};
pub use pin::{PIN_FILE, Repository};
pub use record::{
    Admission, ApprovalNote, RECORD_FILE, ResultRow, RollbackNote, remove as remove_record,
};
pub use signature::APPROVAL_FILE;
pub use stop::{finish, stop_on_signals};

use error::{refuse, tool};
use record::Basis;
use verdict::Side;

/// How long one adapter run may take.
pub const ADAPTER_TIMEOUT: Duration = Duration::from_secs(120);

/// Everything one check needs.
#[derive(Debug, Clone)]
pub struct CheckRequest {
    /// A directory inside the candidate's repository.
    pub repo: PathBuf,
    /// The pinned folder with one signer folder per project.
    pub signers_root: PathBuf,
    /// Project slug; picks the signer list.
    pub project: String,
    /// The policy folder.
    pub policy: PathBuf,
    /// The commit to judge.
    pub candidate: String,
    /// A build output to name in the record.
    pub artifact: Option<PathBuf>,
    /// Judge results only. Refused when the project has a pin.
    pub results_only: bool,
    /// The time limit of one adapter run.
    pub adapter_timeout: Duration,
}

/// The pinned signer folder under `home`: `<home>/.trusty-mpm/rules`.
pub fn signers_root(home: &Path) -> PathBuf {
    home.join(trusty_common::install_paths::MPM_DIR_NAME)
        .join("rules")
}

/// Judge one candidate; write the admission record only on a pass.
///
/// What: removes the old record before any other step, so no refusal or error
/// leaves one behind, and removes it again after a failure, because candidate
/// code ran in between and may have written one. No process of an adapter's
/// group runs any more at that point; one that left the group may.
///
/// # Errors
///
/// [`GateError::Refused`] when a check fails, [`GateError::Tool`] when the
/// check could not be carried out.
///
/// Test: `the_old_record_is_removed_before_candidate_code_runs`,
/// `a_record_written_by_candidate_code_is_removed`.
pub fn check(request: &CheckRequest) -> Result<Admission, GateError> {
    record::remove(&request.policy)?;
    let judged = judge(request).and_then(|admission| {
        stop::proceed()?;
        record::write(&request.policy, &admission)?;
        Ok(admission)
    });
    if judged.is_err() {
        record::remove(&request.policy)?;
    }
    judged
}

fn require_slug(project: &str) -> Result<(), GateError> {
    if policy::is_slug(project) {
        return Ok(());
    }
    Err(tool(format!(
        "--project {project:?} is not a slug of a-z, 0-9 and -"
    )))
}

/// What [`approval_text`] needs.
#[derive(Debug, Clone)]
pub struct TextRequest {
    /// A directory inside the candidate's repository.
    pub repo: PathBuf,
    /// The pinned folder with one signer folder per project.
    pub signers_root: PathBuf,
    pub project: String,
    /// The commit to approve.
    pub candidate: String,
}

/// The approval of every rule change between the pin and a candidate.
///
/// Why: the approver signs a text that names each change, and nobody should
/// write that text by hand.
/// What: reads the pin and the two commits. It runs no candidate code, signs
/// nothing, reads no key and writes nothing. A candidate that checks 3 or 7
/// refuse gets no text.
///
/// # Errors
///
/// [`GateError::Refused`] as in [`check`]; [`GateError::Tool`] without a pin,
/// or when no rule changed, because an empty approval approves nothing.
///
/// Test: `the_printed_text_is_what_the_check_accepts`.
pub fn approval_text(request: &TextRequest) -> Result<Approval, GateError> {
    require_slug(&request.project)?;
    let repo = git::Repo::open(&request.repo)?;
    let places = [("the repository", repo.top())];
    let pin = pin::load(&request.signers_root, &request.project, &places)?
        .ok_or_else(|| pin::missing(&request.signers_root, &request.project))?;
    pin.accept_repository(&repo)?;
    let candidate = repo.commit(&request.candidate)?;
    let surfaces = changes::Surfaces::compile(&pin.surfaces)?;
    changes::judge_paths(&repo, &surfaces, &pin.baseline, &candidate)?;
    let old_tree = changes::tree_files(&repo, &surfaces, &pin.baseline)?;
    let new_tree = changes::tree_files(&repo, &surfaces, &candidate)?;
    changes::refuse_spellings(&surfaces, [&old_tree, &new_tree])?;
    let approval = expected_approval(&pin, &surfaces, &old_tree, &new_tree, &candidate)?;
    if approval.changes.is_empty() {
        return Err(tool(format!(
            "no rule changed between the pin {} and {candidate}: there is nothing to sign",
            pin.baseline
        )));
    }
    Ok(approval)
}

/// Check 7, then the approval that fits every change of the two trees.
fn expected_approval(
    pin: &pin::Pin,
    surfaces: &changes::Surfaces,
    old_tree: &[changes::TreeFile],
    new_tree: &[changes::TreeFile],
    candidate: &str,
) -> Result<Approval, GateError> {
    let old = register::read("baseline", pin, surfaces, old_tree)?;
    let new = register::read("candidate", pin, surfaces, new_tree)?;
    let changes = register::changes(&old, &new, &pin.register)?;
    Ok(Approval::expected(pin, candidate, changes))
}

/// Checks 7 and 8 of a change that is not a rollback.
fn approved(
    request: &CheckRequest,
    repo: &git::Repo,
    pin: &pin::Pin,
    surfaces: &changes::Surfaces,
    [old_tree, new_tree]: [&[changes::TreeFile]; 2],
    candidate: &str,
) -> Result<ApprovalNote, GateError> {
    let expected = expected_approval(pin, surfaces, old_tree, new_tree, candidate)?;
    let signed = signature::verify_approval(request, repo.top())?;
    approval::judge(pin, &expected, signed.as_ref())?;
    Ok(ApprovalNote {
        sha256: signed.as_ref().map(|s| policy_files::sha256_hex(&s.bytes)),
        signer_fingerprint: signed.map(|s| s.fingerprint),
        changes: expected.changes,
    })
}

/// The project's pin, or `None` when the caller asked for results only.
///
/// What: no pin is an error unless the caller asked. With a pin the caller may
/// not ask.
/// Test: `without_a_pin_only_the_flag_checks_results`,
/// `a_missing_pin_is_an_error`.
fn pin_for(request: &CheckRequest, repo: &git::Repo) -> Result<Option<pin::Pin>, GateError> {
    let places = [
        ("the repository", repo.top()),
        ("the policy folder", request.policy.as_path()),
    ];
    let pin = pin::load(&request.signers_root, &request.project, &places)?;
    match (&pin, request.results_only) {
        (Some(_), true) => Err(refuse(
            1,
            "the project has a pin, so --results-only is not allowed",
        )),
        (None, false) => Err(pin::missing(&request.signers_root, &request.project)),
        _ => Ok(pin),
    }
}

fn judge(request: &CheckRequest) -> Result<Admission, GateError> {
    require_slug(&request.project)?;
    if !request.policy.is_dir() {
        return Err(tool(format!(
            "policy folder {} does not exist",
            request.policy.display()
        )));
    }
    let repo = git::Repo::open(&request.repo)?;
    let pin = pin_for(request, &repo)?;
    let verified = signature::verify_policy(request, repo.top())?;
    let rules = policy::parse(&verified.bytes)?;
    rules.accept(&request.project, &verified.principal, chrono::Utc::now())?;
    let previous = match &pin {
        Some(pin) => {
            let previous = pin.accept(&rules, &verified)?;
            pin.accept_repository(&repo)?;
            previous
        }
        // The signer asked for more than the caller does.
        None if rules.exact() => {
            return Err(refuse(
                1,
                "the ruleset needs exact approvals, so --results-only is not allowed",
            ));
        }
        None => None,
    };
    let files = policy_files::load(&request.policy, &rules)?;
    let plan = verdict::Plan::build(&rules, &files)?;

    let named = pin.as_ref().map_or(&rules.baseline, |pin| &pin.baseline);
    let baseline = repo.commit(named)?;
    if baseline != *named {
        return Err(refuse(1, "baseline is not a commit id"));
    }
    let candidate = repo.commit(&request.candidate)?;
    let surfaces = pin.as_ref().map_or(&rules.surfaces, |pin| &pin.surfaces);
    let surfaces = changes::Surfaces::compile(surfaces)?;
    let changed = changes::judge_paths(&repo, &surfaces, &baseline, &candidate)?;

    if pin.is_none() {
        changes::refuse_locked(&changed.locked)?;
    }
    let old_tree = changes::tree_files(&repo, &surfaces, &baseline)?;
    let new_tree = changes::tree_files(&repo, &surfaces, &candidate)?;
    changes::refuse_spellings(&surfaces, [&old_tree, &new_tree])?;
    let trees = [old_tree.as_slice(), new_tree.as_slice()];
    // In a rollback, the files whose results the previous ruleset signs.
    let mut previous_tree = None;
    let basis = match (&pin, previous) {
        (None, _) => Basis::Results,
        (Some(pin), Some(previous)) => {
            let (tree, note) = rollback::judge(request, &repo, pin, previous, &surfaces, trees)?;
            previous_tree = Some(tree);
            Basis::Rollback(note)
        }
        (Some(pin), None) => approved(request, &repo, pin, &surfaces, trees, &candidate)
            .map(Basis::Approval)
            .map_err(|error| match &pin.previous {
                Some(previous) => rollback::explain(error, &repo, previous, &surfaces, &new_tree),
                None => error,
            })?,
    };
    let compared = previous_tree.as_deref().unwrap_or(&old_tree);
    // The files of a rollback are the same, so no result may differ.
    let head = rules.head.as_deref().filter(|_| previous.is_none());

    // Hashed before any candidate code runs.
    let artifact_sha256 = request
        .artifact
        .as_deref()
        .map(policy_files::sha256_of_file)
        .transpose()?;

    let run = |tree: &[changes::TreeFile], with_exempt: bool| {
        let limit = request.adapter_timeout;
        adapter::run(&rules, &files, tree, with_exempt, plan.inputs(), limit)
    };
    let before = run(compared, false)?;
    let after = run(&new_tree, false)?;
    plan.judge(&before, &after, &candidate, head)?;
    // Both sides: a baseline that needs an exempt file shows a false old result.
    for (side, tree, without) in [
        (Side::Baseline, compared, &before),
        (Side::Candidate, new_tree.as_slice(), &after),
    ] {
        if tree.iter().any(|file| file.exempt) {
            plan.judge_exempt(side, without, &run(tree, true)?)?;
        }
    }

    Ok(Admission::new(
        &rules,
        &verified,
        [baseline, candidate],
        artifact_sha256,
        changed.exempt,
        plan.rows(&before, &after),
        basis,
    ))
}
