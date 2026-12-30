//! `tm pr merge`'s batch gate (#14782; replaces the #12404 rollup gate).
//!
//! Why: owner ruling 2026-12-30 — open PRs reach `main` in tested batches. A
//! single merge while a compatible peer waits, a merge with no batch record,
//! and a merge whose evidence went stale are each refused by name. #12404
//! refused only beside reviewed, non-draft peers and let a `rollup/*` head
//! and a bare `--allow-single-merge` through with no record.
//! What: [`gate`] decides, in this order: a repository outside
//! [`GATED_REPOS`] passes with no note and no read; `--auto` refuses
//! ([`AUTO_MERGE_ALLOWED`]); a base other than [`BATCH_BASE`] and a release
//! head ([`is_release_branch`]) pass as recorded exceptions; the open PRs on
//! the base are read and split into held and compatible peers
//! ([`same_group`]). No compatible peer and no record passes, naming the held
//! peers. Otherwise the newest record ([`batch_record::latest`]) must parse,
//! have no [`BatchRecord::gaps`], and name every compatible peer that existed
//! when the batch was grouped. A read that fails is an `Err`; nothing merges.
//! Staleness is read last, just before the merge call
//! ([`super::batch_stale`]).
//! Test: `merge_batch_tests.rs`.

use std::sync::LazyLock;

use regex::Regex;
use serde::Deserialize;

use super::batch_record::{self, BatchRecord, Live};
use super::critic_verdict::{self, VerdictView};
use super::merge::{Label, MergeView};
use super::queue_check::is_hold_label;
use super::{GhRunner, argv};
use crate::cli::PrMergeArgs;

/// The base branch the batch rule binds.
pub(crate) const BATCH_BASE: &str = "main";

/// The repositories the batch rule binds (#14782 ruling 8, Architect 14:26Z:
/// trusty-tools only until the owner rules on the others).
pub(crate) const GATED_REPOS: &[&str] = &["bobmatnyc/trusty-tools"];

/// Whether `tm pr merge --auto` may arm auto-merge (#14782 ruling 7: no).
///
/// Why: auto-merge fires later, on GitHub's side, after the base may have
/// moved; no gate here runs then.
pub(crate) const AUTO_MERGE_ALLOWED: bool = false;

/// A release branch: the `RELEASE_BRANCH_RE` of `scripts/check-tag-ancestry.sh`.
static RELEASE_BRANCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^release/[a-z0-9]+(-[a-z0-9]+)*-(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z]+(\.[0-9A-Za-z]+)*)?$",
    )
    .expect("the release-branch pattern is a valid regex")
});

/// The head-branch prefix of a batch (rollup) PR, which always owes a record.
const ROLLUP_PREFIX: &str = "rollup/";

/// The label prefixes that name a workspace crate.
const CRATE_LABEL_PREFIXES: [&str; 2] = ["trusty-", "tc-"];

/// How many open PRs one list read asks for.
const LIST_LIMIT: usize = 100;

/// What [`gate`] concluded.
#[derive(Debug, Clone)]
pub(crate) enum BatchGate {
    /// Merge. `note` heads the squash body; `record` is the checked record,
    /// boxed so `Refuse` does not carry its size (`clippy::large_enum_variant`).
    Pass {
        note: String,
        record: Option<Box<BatchRecord>>,
    },
    /// Do not merge; the reason starts with its slug.
    Refuse(String),
}

/// One row of the open-PR read.
#[derive(Debug, Deserialize)]
pub(crate) struct Listed {
    pub(crate) number: u64,
    #[serde(default)]
    pub(crate) labels: Vec<Label>,
    #[serde(default, rename = "createdAt")]
    pub(crate) created_at: String,
}

/// Decide whether this PR may merge, and with which note.
///
/// What: see the module doc. `slug` is the resolved `owner/repo`; `verdicts`
/// is the verdict read `merge::run` already made, whose comments hold the
/// record.
/// Test: `pr_14782_a_single_with_a_compatible_peer_refuses_and_names_it`,
/// `pr_14782_a_single_with_no_compatible_peer_merges`,
/// `pr_14782_held_peers_only_merges_and_lists_the_holds`,
/// `pr_14782_a_release_pr_merges_as_an_exception`,
/// `pr_14782_a_non_main_target_merges_as_an_exception`,
/// `pr_14782_auto_refuses`, `pr_14782_a_failed_peer_list_read_refuses`,
/// `pr_14782_another_repo_is_not_gated`.
pub(crate) fn gate<R: GhRunner>(
    gh: &R,
    args: &PrMergeArgs,
    slug: &str,
    view: &MergeView,
    verdicts: &VerdictView,
) -> anyhow::Result<BatchGate> {
    // #14782 ruling 8: other repositories are not gated.
    if !is_gated(slug) {
        return Ok(pass(String::new()));
    }
    // #14782 ruling 7: arming auto-merge is refused; `--disable-auto` is a hold.
    if args.auto && !AUTO_MERGE_ALLOWED {
        return Ok(BatchGate::Refuse(
            "auto-merge-refused: `--auto` arms a merge that GitHub fires later, after the base \
             may have moved, so no batch or staleness check would run then (#14782); merge \
             once the checks settle"
                .to_string(),
        ));
    }
    let base = view.base_ref_name.trim();
    anyhow::ensure!(
        !base.is_empty(),
        "`gh pr view {}` reported no baseRefName, so its peers cannot be listed",
        args.pr
    );
    if base != BATCH_BASE {
        return Ok(pass(format!(
            "Batch rule (#14782): exception, target `{base}` is not `{BATCH_BASE}`."
        )));
    }
    let head_ref = view.head_ref_name.trim();
    if is_release_branch(head_ref) {
        return Ok(pass(format!(
            "Batch rule (#14782): exception, release PR from `{head_ref}`."
        )));
    }
    let own: Vec<&str> = view.labels.iter().map(|l| l.name.as_str()).collect();
    let rows = open_prs(gh, slug, base)?;
    let (held, compatible) = peers(&rows, view.number, &own);
    let record = batch_record::latest(&verdicts.comments);
    let Some(record) = record else {
        // A rollup is a batch by its name: it always owes a record.
        if head_ref.starts_with(ROLLUP_PREFIX) {
            return Ok(BatchGate::Refuse(format!(
                "batch-record-missing: `{head_ref}` is a batch, and no batch record by a trusted \
                 role is on this PR; post one per `tm-workflow`, \"Rollup Merge\" (#14782)"
            )));
        }
        if compatible.is_empty() {
            return Ok(pass(no_peer_note(&held)));
        }
        let named = numbers(compatible.iter().map(|r| r.number));
        return Ok(BatchGate::Refuse(format!(
            "single-with-peer: {named} wait for `{base}` in the same crate group, and no batch \
             record is on this PR — merge them as one batch, or record a batch of one that \
             excludes each of them with a reason (`tm-workflow`, \"Rollup Merge\"; #14782)"
        )));
    };
    let record = match record {
        Ok(record) => record,
        Err(why) => return Ok(BatchGate::Refuse(format!("batch-record-incomplete: {why}"))),
    };
    let live = Live {
        repo: slug,
        base,
        rollup: &view.rollup,
        verdict_on_head: critic_verdict::latest_on_head(verdicts),
    };
    let gaps = record.gaps(&live);
    if !gaps.is_empty() {
        return Ok(BatchGate::Refuse(format!(
            "batch-record-incomplete: {}",
            gaps.join("; ")
        )));
    }
    let uncovered = uncovered(&record, &compatible);
    if !uncovered.is_empty() {
        return Ok(BatchGate::Refuse(format!(
            "single-with-peer: {} existed when the batch was grouped and are neither members nor \
             excluded with a reason in the batch record (#14782)",
            numbers(uncovered.into_iter())
        )));
    }
    Ok(BatchGate::Pass {
        note: format!(
            "Batch rule (#14782): batch of {} at base {}.",
            record.members.len(),
            record.base_sha
        ),
        record: Some(Box::new(record)),
    })
}

/// Whether the batch rule binds `slug`, in any spelling [`literal_repo`]
/// reads; a spelling it cannot read is gated (#14782 critic C3, C4).
///
/// Test: `pr_14782_another_repo_is_not_gated`,
/// `pr_14782_every_spelling_of_the_repo_is_gated`.
pub(crate) fn is_gated(slug: &str) -> bool {
    literal_repo(slug).is_none_or(|slug| GATED_REPOS.iter().any(|r| r.eq_ignore_ascii_case(&slug)))
}

/// The `owner/repo` a repository spelling names, or `None` when it is not a
/// literal one.
///
/// What: reads `OWNER/REPO`, `HOST/OWNER/REPO`, a `https://` or `ssh://` URL,
/// `git@HOST:OWNER/REPO`, each with or without `.git`, and a PR URL
/// (`…/OWNER/REPO/pull/N`). A placeholder or variable (`{owner}`, `$REPO`),
/// an `=`, a glob and an empty part are `None`, which [`is_gated`] gates.
/// Test: `pr_14782_every_spelling_of_the_repo_is_gated`.
pub(crate) fn literal_repo(value: &str) -> Option<String> {
    let v = value.trim().trim_matches(['\'', '"']);
    let v = v.split_once("://").map_or(v, |(_, rest)| rest);
    let v = v
        .strip_prefix("git@")
        .map_or_else(|| v.to_string(), |r| r.replacen(':', "/", 1));
    let mut parts: Vec<&str> = v.trim_end_matches('/').split('/').collect();
    if let Some(at) = parts.iter().position(|p| *p == "pull" || *p == "pulls") {
        parts.truncate(at);
    }
    let [.., owner, repo] = parts[..] else {
        return None;
    };
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let ok = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (ok(owner) && ok(repo)).then(|| format!("{owner}/{repo}"))
}

fn pass(note: String) -> BatchGate {
    BatchGate::Pass { note, record: None }
}

/// The note of a merge with no compatible peer: every held PR is named.
fn no_peer_note(held: &[&Listed]) -> String {
    if held.is_empty() {
        return "Batch rule (#14782): no compatible peer was open.".to_string();
    }
    let named: Vec<String> = held
        .iter()
        .map(|r| {
            let holds: Vec<&str> = r
                .labels
                .iter()
                .filter(|l| is_hold_label(&l.name))
                .map(|l| l.name.trim())
                .collect();
            format!("#{} ({})", r.number, holds.join(", "))
        })
        .collect();
    format!(
        "Batch rule (#14782): exception, a hold on every peer: {}.",
        named.join(", ")
    )
}

/// `#a, #b` in ascending order.
fn numbers(ns: impl Iterator<Item = u64>) -> String {
    let mut ns: Vec<u64> = ns.collect();
    ns.sort_unstable();
    let named: Vec<String> = ns.iter().map(|n| format!("#{n}")).collect();
    named.join(", ")
}

/// Whether `head_ref` is a release branch, `release/<crate>-<semver>`.
///
/// What: [`RELEASE_BRANCH`], the `RELEASE_BRANCH_RE` of
/// `scripts/check-tag-ancestry.sh`, so `release/d66` is not one.
/// Test: `pr_14782_a_release_pr_merges_as_an_exception`.
pub(crate) fn is_release_branch(head_ref: &str) -> bool {
    RELEASE_BRANCH.is_match(head_ref)
}

/// The crate labels of a PR: labels naming a workspace crate.
fn crate_labels<'a>(labels: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    labels
        .map(str::trim)
        .filter(|l| CRATE_LABEL_PREFIXES.iter().any(|p| l.starts_with(p)))
        .collect()
}

/// Whether two PRs with these labels are in one crate group.
///
/// Why (#14782 open question 1, default ruling): a batch shares one combined
/// CI run, which is cheapest for PRs that touch the same crates.
/// What: their crate labels intersect. A PR with no crate label is in every
/// group, so a missing label can never let a single merge through.
/// Test: `pr_14782_same_group_is_crate_label_intersection`.
pub(crate) fn same_group(a: &[&str], b: &[&str]) -> bool {
    let (a, b) = (
        crate_labels(a.iter().copied()),
        crate_labels(b.iter().copied()),
    );
    a.is_empty() || b.is_empty() || a.iter().any(|l| b.contains(l))
}

/// Split the open PRs other than `pr` into held and compatible peers.
///
/// What: a hold label ([`is_hold_label`]) makes a PR held; an unheld PR in
/// [`same_group`] is compatible. A draft is a peer like any other (rule 2).
/// Test: `pr_14782_a_draft_peer_counts`.
fn peers<'a>(rows: &'a [Listed], pr: u64, own: &[&str]) -> (Vec<&'a Listed>, Vec<&'a Listed>) {
    let mut held = Vec::new();
    let mut compatible = Vec::new();
    for row in rows.iter().filter(|r| r.number != pr) {
        if row.labels.iter().any(|l| is_hold_label(&l.name)) {
            held.push(row);
            continue;
        }
        let theirs: Vec<&str> = row.labels.iter().map(|l| l.name.as_str()).collect();
        if same_group(own, &theirs) {
            compatible.push(row);
        }
    }
    (held, compatible)
}

/// The compatible peers the record leaves out, opened no later than grouping.
///
/// Why (rule 4): no batch waits for a PR that did not exist when it was
/// grouped. A peer whose `createdAt` does not parse counts as old.
/// Test: `pr_14782_a_peer_left_out_of_the_record_refuses`,
/// `pr_14782_a_peer_opened_after_grouping_does_not_hold_the_batch`.
fn uncovered(record: &BatchRecord, compatible: &[&Listed]) -> Vec<u64> {
    let grouped = record.grouped();
    compatible
        .iter()
        .filter(|r| !record.covers(r.number))
        .filter(|r| {
            let created = batch_record::stamp(&r.created_at);
            !matches!((created, grouped), (Some(c), Some(g)) if c > g)
        })
        .map(|r| r.number)
        .collect()
}

/// Every open PR on `base`.
///
/// What: one `gh pr list`; a failed or unparseable read, or one that fills
/// [`LIST_LIMIT`], is an error.
/// Test: `pr_14782_a_failed_peer_list_read_refuses`.
fn open_prs<R: GhRunner>(gh: &R, slug: &str, base: &str) -> anyhow::Result<Vec<Listed>> {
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
        "number,isDraft,labels,createdAt",
    ]);
    let stdout = gh.run(&a)?.stdout_ok(&a)?;
    let rows: Vec<Listed> = serde_json::from_str(&stdout)
        .map_err(|e| anyhow::anyhow!("cannot parse `gh pr list` JSON: {e}"))?;
    anyhow::ensure!(
        rows.len() < LIST_LIMIT,
        "`gh pr list` returned {LIST_LIMIT} open PRs on `{base}`, so some went unread"
    );
    Ok(rows)
}

#[cfg(test)]
#[path = "merge_batch_tests.rs"]
mod tests;
