//! `tm pr merge`'s staleness check (#14782).
//!
//! Why: owner ruling 2026-12-30 — a merge whose evidence is stale is refused:
//! the base or a member head moved after the test. The check must run on
//! GitHub's state as it is when the merge is called, not when it was grouped.
//! What: [`refusal`] reads the base tip and its commit time in one GraphQL
//! call. With a batch record, the base must still be `base_sha`, and each
//! member PR must still be open at its recorded head, or behind it (a member
//! not yet pushed, read with GitHub's compare API). With no record, the base
//! must not have moved after the head's checks started ([`tested_at`]). It
//! runs for every merge (#14782 open question 5, default ruling). A failed
//! read is an `Err`; nothing merges.
//! Residual: GitHub's merge call can pin the head (`--match-head-commit`) but
//! not the base, so a base push between this read and that call is not seen.
//! Test: `merge_batch_tests.rs` (`pr_14782_a_moved_*`, `pr_14782_an_unpushed_*`).

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::batch_record::{BatchRecord, stamp};
use super::merge::MergeView;
use super::rollup::{RollupEntry, deciding_per_check};
use super::{GhRunner, argv};

/// The base tip and its commit time.
const BASE_TIP: &str = "query($owner:String!,$name:String!,$ref:String!){repository(owner:$owner,\
name:$name){ref(qualifiedName:$ref){target{oid ... on Commit{committedDate}}}}}";

/// The base tip, as [`BASE_TIP`] answers it through `--jq`.
#[derive(Debug, Deserialize)]
struct Tip {
    oid: String,
    #[serde(default, rename = "committedDate")]
    committed: String,
}

/// One member PR's state and head.
#[derive(Debug, Deserialize)]
struct MemberLive {
    #[serde(default)]
    state: String,
    #[serde(default, rename = "headRefOid")]
    head: String,
}

/// The refusal for stale evidence, or `None` when nothing moved.
///
/// What: see the module doc. Every reason starts `stale-evidence:`.
/// Test: `pr_14782_a_moved_base_refuses`, `pr_14782_a_moved_member_head_refuses`,
/// `pr_14782_an_unpushed_member_behind_the_record_merges`,
/// `pr_14782_a_single_whose_base_moved_after_its_checks_refuses`.
pub(crate) fn refusal<R: GhRunner>(
    gh: &R,
    slug: &str,
    view: &MergeView,
    record: Option<&BatchRecord>,
) -> anyhow::Result<Option<String>> {
    let base = view.base_ref_name.trim();
    let tip = base_tip(gh, slug, base)?;
    let Some(record) = record else {
        return Ok(single_refusal(base, &tip, &view.rollup));
    };
    let head = view.head_ref_oid.trim();
    if head != record.combined_head {
        return Ok(Some(format!(
            "stale-evidence: the PR head moved {} -> {head} after the batch was tested (#14782)",
            record.combined_head
        )));
    }
    if tip.oid != record.base_sha {
        return Ok(Some(format!(
            "stale-evidence: the base `{base}` moved {} -> {} after the batch was tested; \
             build and test the batch again (#14782)",
            record.base_sha, tip.oid
        )));
    }
    for m in record.members.iter().filter(|m| m.number != view.number) {
        if let Some(reason) = member_refusal(gh, slug, m.number, &m.head)? {
            return Ok(Some(reason));
        }
    }
    Ok(None)
}

/// The refusal of a merge with no record: the base moved after its checks.
fn single_refusal(base: &str, tip: &Tip, rollup: &[RollupEntry]) -> Option<String> {
    // No check at all: nothing was tested, and the checks gate already ruled.
    if rollup.is_empty() {
        return None;
    }
    let Some(tested) = tested_at(rollup) else {
        return Some(
            "stale-evidence: no check on the head says when it started, so the guard cannot \
             tell whether the base moved after the test (#14782)"
                .to_string(),
        );
    };
    match stamp(&tip.committed) {
        Some(landed) if landed <= tested => None,
        Some(landed) => Some(format!(
            "stale-evidence: the base `{base}` moved to {} at {} after the checks started at {}; \
             run the checks again on the current base (#14782)",
            tip.oid,
            landed.to_rfc3339(),
            tested.to_rfc3339()
        )),
        None => Some(format!(
            "stale-evidence: GitHub gave no commit time for `{base}` at {} (#14782)",
            tip.oid
        )),
    }
}

/// When the test of the head started: the earliest start among the latest
/// run of each check; `None` when no such run names a start.
///
/// Test: `pr_14782_a_single_whose_base_moved_after_its_checks_refuses`.
pub(crate) fn tested_at(rollup: &[RollupEntry]) -> Option<DateTime<Utc>> {
    deciding_per_check(rollup)
        .into_iter()
        .filter_map(|e| e.started())
        .min()
}

/// The refusal for member `n` recorded at `head`, or `None` when it holds.
fn member_refusal<R: GhRunner>(
    gh: &R,
    slug: &str,
    n: u64,
    head: &str,
) -> anyhow::Result<Option<String>> {
    let num = n.to_string();
    let a = argv(&[
        "pr",
        "view",
        &num,
        "--repo",
        slug,
        "--json",
        "state,headRefOid",
    ]);
    let live: MemberLive = serde_json::from_str(&gh.run(&a)?.stdout_ok(&a)?)
        .map_err(|e| anyhow::anyhow!("cannot parse the state of member #{n}: {e}"))?;
    if !live.state.eq_ignore_ascii_case("OPEN") {
        return Ok(Some(format!(
            "stale-evidence: member #{n} is {} (#14782)",
            live.state.trim().to_uppercase()
        )));
    }
    if live.head == head {
        return Ok(None);
    }
    // #14782 (open question 2, default ruling): a member grouped before its
    // push sits ahead of its PR head; anything else moved.
    let path = format!("repos/{slug}/compare/{}...{head}", live.head);
    let c = argv(&["api", &path, "--jq", ".status"]);
    let status = gh.run(&c)?.stdout_ok(&c)?;
    if status.trim() == "ahead" {
        return Ok(None);
    }
    Ok(Some(format!(
        "stale-evidence: member #{n} moved {head} -> {} after the batch was tested (#14782)",
        live.head
    )))
}

/// The tip of `base` and its commit time.
fn base_tip<R: GhRunner>(gh: &R, slug: &str, base: &str) -> anyhow::Result<Tip> {
    let (owner, name) = slug
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("`{slug}` is not owner/repo"))?;
    let query = format!("query={BASE_TIP}");
    let owner = format!("owner={owner}");
    let name = format!("name={name}");
    let qualified = format!("ref=refs/heads/{base}");
    let a = argv(&[
        "api",
        "graphql",
        "-f",
        &query,
        "-f",
        &owner,
        "-f",
        &name,
        "-f",
        &qualified,
        "--jq",
        ".data.repository.ref.target",
    ]);
    let tip: Tip = serde_json::from_str(&gh.run(&a)?.stdout_ok(&a)?)
        .map_err(|e| anyhow::anyhow!("cannot read the tip of `{base}`: {e}"))?;
    anyhow::ensure!(
        super::queue_batch::is_full_sha(&tip.oid),
        "GitHub gave no full sha for `{base}`"
    );
    Ok(tip)
}
