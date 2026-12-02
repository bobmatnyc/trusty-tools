//! `tm pr merge`'s rollup gate (#12404).
//!
//! Why: owner ruling Dhh — reviewed PRs reach main as ONE rollup (one CI run,
//! one remote build gate, one pin). `tm pr merge` still merged one PR at a time while
//! other reviewed PRs waited for the same branch.
//!
//! What: [`gate`] lists the other open PRs on the base branch and keeps the
//! ones "reviewed and waiting": not draft, no hold label, no open code-critic
//! BLOCK ([`critic_verdict::assess`]) and an APPROVE or WARN pinned to the head
//! ([`critic_verdict::cleared_on_head`]). Any such PR refuses the merge, naming
//! them and the `tm-workflow` rollup procedure. A head branch under `rollup/`
//! passes, and so does `--allow-single-merge`, which skips the read and is
//! logged. A read that fails is an error; the caller propagates it and
//! nothing merges.
//!
//! Test: `merge_rollup_tests.rs`.

use anyhow::Context as _;
use serde::Deserialize;

use super::critic_verdict;
use super::merge::{Label, MergeView};
use super::queue_check::is_hold_label;
use super::{GhRunner, argv, repo_slug};
use crate::cli::PrMergeArgs;

/// The head-branch prefix of a rollup PR, which this gate never holds.
const ROLLUP_PREFIX: &str = "rollup/";

/// The procedure a refusal points to.
const PROCEDURE: &str = "`tm-workflow`, section \"Rollup Merge — Reviewed PRs Land as One\"";

/// How many open PRs one list read asks for.
const LIST_LIMIT: usize = 100;

/// What [`gate`] concluded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RollupGate {
    /// No reviewed PR waits beside this one, or this PR is a rollup.
    Pass,
    /// `--allow-single-merge` skipped the check; the caller logs it.
    Overridden,
    /// Do not merge; this is the reason.
    Refuse(String),
}

/// One row of the `gh pr list` read.
#[derive(Debug, Deserialize)]
struct Listed {
    number: u64,
    #[serde(default, rename = "isDraft")]
    is_draft: bool,
    #[serde(default)]
    labels: Vec<Label>,
}

/// Decide whether this PR may merge on its own.
///
/// Why (#12404): a single merge while other reviewed PRs wait spends one CI
/// run, one gate and one pin per PR, which the rollup ruling replaced.
/// What: `rollup/*` heads pass; `--allow-single-merge` is
/// [`RollupGate::Overridden`] with no read; otherwise [`waiting_peers`] on the
/// view's base, and any waiting PR is a refusal naming them. A view with no
/// `baseRefName`, an unresolvable repo, or a failed read is an `Err`.
/// Test: `pr_12404_a_reviewed_peer_refuses_and_names_it`,
/// `pr_12404_a_rollup_branch_merges`, `pr_12404_the_override_merges_and_is_logged`,
/// `pr_12404_a_failed_list_read_refuses`.
pub(crate) fn gate<R: GhRunner>(
    gh: &R,
    args: &PrMergeArgs,
    view: &MergeView,
) -> anyhow::Result<RollupGate> {
    if view.head_ref_name.trim().starts_with(ROLLUP_PREFIX) {
        return Ok(RollupGate::Pass);
    }
    if args.allow_single_merge {
        return Ok(RollupGate::Overridden);
    }
    let base = view.base_ref_name.trim();
    anyhow::ensure!(
        !base.is_empty(),
        "`gh pr view {}` reported no baseRefName, so the PRs waiting for it cannot be listed",
        args.pr
    );
    let slug = repo_slug(gh, args.repo.as_deref())?;
    let waiting = waiting_peers(gh, &slug, base, args.pr)?;
    if waiting.is_empty() {
        return Ok(RollupGate::Pass);
    }
    let named: Vec<String> = waiting.iter().map(|n| format!("#{n}")).collect();
    Ok(RollupGate::Refuse(format!(
        "{} other reviewed PR(s) wait for `{base}`: {} — reviewed PRs reach `{base}` as one \
         rollup; build one per {PROCEDURE}, or pass `--allow-single-merge` (logged)",
        waiting.len(),
        named.join(", ")
    )))
}

/// The other open PRs on `base` that are reviewed and waiting, ascending.
///
/// What: one `gh pr list`, then one verdict read per non-draft, unheld PR
/// other than `pr`. A failed or unparseable read is an error; a list that
/// fills [`LIST_LIMIT`] is an error too, since PRs past it went unread.
/// Test: `pr_12404_drafts_held_and_unreviewed_peers_do_not_wait`,
/// `pr_12404_a_failed_peer_verdict_read_refuses`.
fn waiting_peers<R: GhRunner>(gh: &R, slug: &str, base: &str, pr: u64) -> anyhow::Result<Vec<u64>> {
    let limit = LIST_LIMIT.to_string();
    let a = argv(&[
        "pr",
        "list",
        "--repo",
        slug,
        "--base",
        base,
        "--state",
        "open",
        "--limit",
        &limit,
        "--json",
        "number,isDraft,labels",
    ]);
    let stdout = gh.run(&a)?.stdout_ok(&a)?;
    let rows: Vec<Listed> = serde_json::from_str(&stdout)
        .map_err(|e| anyhow::anyhow!("cannot parse `gh pr list` JSON: {e}"))?;
    anyhow::ensure!(
        rows.len() < LIST_LIMIT,
        "`gh pr list` returned {LIST_LIMIT} open PRs on `{base}`, so some went unread"
    );
    let mut waiting = Vec::new();
    for row in rows {
        if row.number == pr || row.is_draft || row.labels.iter().any(|l| is_hold_label(&l.name)) {
            continue;
        }
        let n = row.number.to_string();
        let verdicts = critic_verdict::read(gh, argv(&["pr", "view", &n, "--repo", slug]))
            .with_context(|| format!("cannot read the code-critic verdicts on #{n}"))?;
        if critic_verdict::assess(&verdicts).refusal.is_none()
            && critic_verdict::cleared_on_head(&verdicts)
        {
            waiting.push(row.number);
        }
    }
    waiting.sort_unstable();
    Ok(waiting)
}

/// The line that heads the squash commit body of an overridden merge.
///
/// Why (#12404): the override's use must be logged where it outlives the
/// terminal; the landing commit on the base branch is that record.
/// Test: `pr_12404_the_override_merges_and_is_logged`.
pub(crate) fn override_note() -> &'static str {
    "Merged singly via `tm pr merge --allow-single-merge` (#12404); the rollup check was skipped."
}

#[cfg(test)]
#[path = "merge_rollup_tests.rs"]
mod tests;
