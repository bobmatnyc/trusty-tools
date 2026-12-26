//! The rule gate: refuse a business-rule change without a signed approval.
//!
//! Why: an agent can change a rule and its tests together, so green tests do
//! not show that anyone approved the new results. The gate compares the
//! results of a candidate commit with a signed baseline and signed examples.
//! What: [`check`] runs six checks in order and stops at the first that finds
//! something: 1 the signature, expiry and digests of the policy; 2 rules that
//! contradict each other; 3 changed paths no surface names; 4 changes to
//! locked paths; 5 every signed example; 6 every result that differs from the
//! baseline, or that an exempt file changes. No model, no daemon and no network is used. The adapter runs
//! candidate code with the caller's rights: this is not a sandbox. See
//! `docs/reference/rule-gate.md`.
//! Test: `tests/rule_gate_check.rs` end to end; each submodule has unit tests.

mod adapter;
mod changes;
mod error;
mod git;
mod host;
mod policy;
mod policy_files;
mod record;
mod signature;
mod stop;
mod verdict;

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use error::{EXIT_REFUSED, EXIT_TOOL_ERROR, GateError, Refusal};
pub use record::{Admission, RECORD_FILE, ResultRow, remove as remove_record};
pub use stop::{finish, stop_on_signals};

use error::{refuse, tool};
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

fn judge(request: &CheckRequest) -> Result<Admission, GateError> {
    if !policy::is_slug(&request.project) {
        return Err(tool(format!(
            "--project {:?} is not a slug of a-z, 0-9 and -",
            request.project
        )));
    }
    if !request.policy.is_dir() {
        return Err(tool(format!(
            "policy folder {} does not exist",
            request.policy.display()
        )));
    }
    let repo = git::Repo::open(&request.repo)?;
    let verified = signature::verify_policy(request, repo.top())?;
    let rules = policy::parse(&verified.bytes)?;
    rules.accept(&request.project, &verified.principal, chrono::Utc::now())?;
    let files = policy_files::load(&request.policy, &rules)?;
    let plan = verdict::Plan::build(&rules, &files)?;

    let baseline = repo.commit(&rules.baseline)?;
    if baseline != rules.baseline {
        return Err(refuse(1, "baseline is not a commit id"));
    }
    let candidate = repo.commit(&request.candidate)?;
    let surfaces = changes::Surfaces::compile(&rules.surfaces)?;
    let changed_exempt = changes::judge_paths(&repo, &surfaces, &baseline, &candidate)?;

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
    let old_tree = changes::tree_files(&repo, &surfaces, &baseline)?;
    let before = run(&old_tree, false)?;
    let new_tree = changes::tree_files(&repo, &surfaces, &candidate)?;
    let after = run(&new_tree, false)?;
    plan.judge(&before, &after, &candidate, rules.head.as_deref())?;
    // Both sides: a baseline that needs an exempt file shows a false old result.
    for (side, tree, without) in [
        (Side::Baseline, &old_tree, &before),
        (Side::Candidate, &new_tree, &after),
    ] {
        if tree.iter().any(|file| file.exempt) {
            plan.judge_exempt(side, without, &run(tree, true)?)?;
        }
    }

    Ok(Admission::new(
        &rules,
        &verified,
        candidate,
        artifact_sha256,
        changed_exempt,
        plan.rows(&before, &after),
    ))
}
